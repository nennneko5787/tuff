//! Floodgate handshake support: decrypt the data Geyser appends to the
//! handshake hostname, read the Bedrock player it describes, and fetch that
//! player's uploaded skin so a backend that is not a Floodgate plugin (tuff)
//! can show the real Bedrock skin.
//!
//! The wire format is the one `org.geysermc.floodgate.crypto` /
//! `org.geysermc.floodgate.util` (in Geyser's `common` module) define:
//!
//! - The handshake `server_address` carries `^Floodgate^` + a version byte
//!   (`0x3E + version`) followed by the encrypted payload, split off with `\0`.
//! - The payload is `base64(iv) ! base64(ciphertext)` where the ciphertext is
//!   AES-128-GCM (12-byte IV, 128-bit tag) under the shared `key.pem` (16 raw
//!   bytes, despite the name).
//! - The decrypted text is `BedrockData`: twelve `\0`-separated fields. It
//!   carries no skin; the skin is fetched from the upload service over a
//!   WebSocket using the `subscribeId` / `verifyCode` fields, or from the
//!   global API's stored skin by the player's Bedrock xuid (which is the low
//!   64 bits of a Floodgate UUID).

use std::sync::OnceLock;
use std::time::Duration;

use aes_gcm::aead::Aead;
use aes_gcm::{Aes128Gcm, KeyInit, Nonce};
use base64::Engine;
use futures_util::StreamExt;
use serde_json::Value;
use tokio::sync::mpsc;

/// The identifier every Floodgate handshake part starts with.
pub const IDENTIFIER: &[u8] = b"^Floodgate^";
/// The only data version this reads.
pub const VERSION: u8 = 0;
/// The upload service's WebSocket endpoint.
pub const WEBSOCKET_URL: &str = "wss://api.geysermc.org/ws";
/// The global API endpoint returning the most recently converted skin for an
/// xuid (`/v2/skin/{xuid}`).
pub const SKIN_API_URL: &str = "https://api.geysermc.org/v2/skin";
/// `WebsocketEventType.SKIN_UPLOADED`.
const EVENT_SKIN_UPLOADED: i64 = 3;
/// How long to wait for the upload service to answer.
pub const SKIN_TIMEOUT: Duration = Duration::from_secs(10);

/// The shared AES key from `key.pem` (16 raw bytes).
#[derive(Clone)]
pub struct Key([u8; 16]);

impl Key {
    pub fn new(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    /// Reads the key file: 16 raw bytes, as `AesKeyProducer.produceFrom` does.
    pub fn from_file(path: &std::path::Path) -> anyhow::Result<Self> {
        let bytes = std::fs::read(path)
            .map_err(|err| anyhow::anyhow!("could not read {}: {err}", path.display()))?;
        let key: [u8; 16] = bytes
            .try_into()
            .map_err(|_| anyhow::anyhow!("Floodgate key {} must be 16 bytes", path.display()))?;
        Ok(Self(key))
    }
}

/// The header for `version`: `^Floodgate^` + `0x3E + version`.
fn header(version: u8) -> Vec<u8> {
    let mut header = IDENTIFIER.to_vec();
    header.push(0x3E + version);
    header
}

/// The data version of a handshake part, or `None` when it is not Floodgate
/// data (the `FloodgateCipher.version` rule).
pub fn version(part: &str) -> Option<u8> {
    let bytes = part.as_bytes();
    if bytes.len() <= IDENTIFIER.len() {
        return None;
    }
    if &bytes[..IDENTIFIER.len()] != IDENTIFIER {
        return None;
    }
    Some(bytes[IDENTIFIER.len()].wrapping_sub(0x3E))
}

/// Splits a handshake `server_address` into `(floodgate_data, version)`,
/// ignoring the real hostname (the `separateHostname` rule).
pub fn separate(server_address: &str) -> (Option<&str>, Option<u8>) {
    for part in server_address.split('\0') {
        if let Some(version) = version(part) {
            return (Some(part), Some(version));
        }
    }
    (None, None)
}

/// Whether a login handshake carries Floodgate data (any version), as Geyser
/// appends for Bedrock players even when this server does not decrypt it.
pub fn is_bedrock_handshake(server_address: &str) -> bool {
    separate(server_address).0.is_some()
}

/// A Floodgate UUID has zero most-significant 64 bits
/// (`00000000-0000-0000-xxxx-xxxxxxxxxxxx`), like Floodgate's
/// `isFloodgateId`. Linked Bedrock accounts use their Java UUID instead, so
/// the handshake check catches those too.
pub fn is_floodgate_uuid(uuid: u128) -> bool {
    uuid >> 64 == 0
}

/// The Bedrock xuid of an unlinked Floodgate player, whose UUID is
/// `00000000-0000-0000-xxxx-xxxxxxxxxxxx` with the xuid in its low bits.
pub fn floodgate_xuid(uuid: u128) -> Option<u64> {
    let xuid = uuid as u64;
    (uuid >> 64 == 0 && xuid != 0).then_some(xuid)
}

/// Whether this login is a Floodgate/Bedrock player: either the handshake
/// carries Floodgate data or the profile UUID has Floodgate's format.
pub fn is_bedrock_player(server_address: &str, uuid: u128) -> bool {
    is_bedrock_handshake(server_address) || is_floodgate_uuid(uuid)
}

/// Decrypts a Floodgate handshake part into the `BedrockData` text.
pub fn decrypt(key: &Key, part: &str) -> anyhow::Result<String> {
    let bytes = part.as_bytes();
    let header = header(VERSION);
    if bytes.len() <= header.len() || &bytes[..header.len()] != header.as_slice() {
        anyhow::bail!("not a version {VERSION} Floodgate header");
    }
    let rest = &bytes[header.len()..];
    // base64 never contains `!` (0x21), so the first one is the splitter.
    let split = rest
        .iter()
        .position(|&b| b == 0x21)
        .ok_or_else(|| anyhow::anyhow!("Floodgate data has no iv/ciphertext splitter"))?;
    let iv = base64::engine::general_purpose::STANDARD
        .decode(&rest[..split])
        .map_err(|err| anyhow::anyhow!("bad Floodgate iv: {err}"))?;
    if iv.len() != 12 {
        anyhow::bail!("bad Floodgate iv length");
    }
    let ciphertext = base64::engine::general_purpose::STANDARD
        .decode(&rest[split + 1..])
        .map_err(|err| anyhow::anyhow!("bad Floodgate ciphertext: {err}"))?;
    let cipher = Aes128Gcm::new_from_slice(&key.0)
        .map_err(|err| anyhow::anyhow!("bad Floodgate key: {err}"))?;
    let nonce = Nonce::from_slice(&iv);
    let plaintext = cipher
        .decrypt(nonce, ciphertext.as_slice())
        .map_err(|_| anyhow::anyhow!("Floodgate decryption failed"))?;
    String::from_utf8(plaintext).map_err(|_| anyhow::anyhow!("Floodgate data is not UTF-8"))
}

/// Encrypts `text` the way the proxy does (for tests and tooling).
#[cfg(test)]
pub fn encrypt(key: &Key, text: &str) -> Vec<u8> {
    use rand::RngCore;
    let cipher = Aes128Gcm::new_from_slice(&key.0).unwrap();
    let mut iv = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut iv);
    let nonce = Nonce::from_slice(&iv);
    let ciphertext = cipher.encrypt(nonce, text.as_bytes()).unwrap();
    let mut out = header(VERSION);
    out.extend_from_slice(
        base64::engine::general_purpose::STANDARD
            .encode(iv)
            .as_bytes(),
    );
    out.push(0x21);
    out.extend_from_slice(
        base64::engine::general_purpose::STANDARD
            .encode(ciphertext)
            .as_bytes(),
    );
    out
}

/// The fields of a decrypted `BedrockData`, in the order they are serialized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BedrockData {
    pub version: String,
    pub username: String,
    pub xuid: String,
    pub device_os: i32,
    pub language_code: String,
    pub ui_profile: i32,
    pub input_mode: i32,
    pub ip: String,
    /// The raw linked-player field, kept as-is (only the skin needs the rest).
    pub linked_player: Option<String>,
    pub from_proxy: bool,
    pub subscribe_id: i32,
    pub verify_code: String,
}

impl BedrockData {
    /// Parses the twelve `\0`-separated fields (`BedrockData.fromString`).
    pub fn parse(text: &str) -> Option<Self> {
        let fields: Vec<&str> = text.split('\0').collect();
        if fields.len() != 12 {
            return None;
        }
        let linked = fields[8];
        Some(Self {
            version: fields[0].to_owned(),
            username: fields[1].to_owned(),
            xuid: fields[2].to_owned(),
            device_os: fields[3].parse().ok()?,
            language_code: fields[4].to_owned(),
            ui_profile: fields[5].parse().ok()?,
            input_mode: fields[6].parse().ok()?,
            ip: fields[7].to_owned(),
            linked_player: (linked != "null").then(|| linked.to_owned()),
            from_proxy: fields[9] == "1",
            subscribe_id: fields[10].parse().ok()?,
            verify_code: fields[11].to_owned(),
        })
    }
}

/// A Java `textures` property value and its signature, as the upload service
/// reports them (`SkinDataImpl`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skin {
    pub value: String,
    pub signature: String,
}

/// The upload-service subscription fields carried by a Floodgate handshake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkinSubscription {
    pub subscribe_id: i32,
    pub verify_code: String,
}

/// Reads the upload-service subscription from a handshake's Floodgate data, if
/// this key can read it and Geyser included a subscription.
pub fn skin_subscription(key: &Key, server_address: &str) -> Option<SkinSubscription> {
    let (part, version) = separate(server_address);
    if version != Some(VERSION) {
        return None;
    }
    let data = match part
        .and_then(|part| decrypt(key, part).ok())
        .and_then(|text| BedrockData::parse(&text))
    {
        Some(data) => data,
        None => {
            log::warn!(
                "floodgate: could not read the Bedrock handshake (wrong key or corrupt data)"
            );
            return None;
        }
    };
    if data.subscribe_id < 0 {
        log::debug!(
            "floodgate: Bedrock handshake from {} has no skin subscription ({})",
            data.username,
            data.subscribe_id
        );
        return None;
    }
    log::info!(
        "floodgate: Bedrock handshake from {} (subscribe {})",
        data.username,
        data.subscribe_id
    );
    Some(SkinSubscription {
        subscribe_id: data.subscribe_id,
        verify_code: data.verify_code,
    })
}

/// Fetches the uploaded skin for a `subscribeId` / `verifyCode` pair, or
/// `None` when there is nothing to fetch (no subscription, or no answer).
pub async fn fetch_skin(subscribe_id: i32, verify_code: &str) -> Option<Skin> {
    if subscribe_id == -1 {
        log::debug!("floodgate: no skin subscription (subscribe id -1)");
        return None;
    }
    let url = format!("{WEBSOCKET_URL}?subscribed_to={subscribe_id}&verify_code={verify_code}");
    let (mut socket, _) = match tokio_tungstenite::connect_async(url).await {
        Ok(connected) => connected,
        Err(error) => {
            log::warn!("floodgate: skin websocket connect failed: {error}");
            return None;
        }
    };
    while let Some(message) = socket.next().await {
        let text = match message.ok()? {
            tokio_tungstenite::tungstenite::Message::Text(text) => text,
            tokio_tungstenite::tungstenite::Message::Close(_) => return None,
            _ => continue,
        };
        let json: Value = match serde_json::from_str(text.as_str()) {
            Ok(json) => json,
            Err(_) => continue,
        };
        if json.get("event_id").and_then(Value::as_i64) != Some(EVENT_SKIN_UPLOADED) {
            continue;
        }
        if !json
            .get("success")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            log::warn!("floodgate: skin upload failed for subscribe {subscribe_id}");
            return None;
        }
        let data = json.get("data")?;
        let value = data.get("value")?.as_str()?.to_owned();
        let signature = data.get("signature")?.as_str()?.to_owned();
        return Some(Skin { value, signature });
    }
    None
}

/// The global API's stored skin for `xuid`, or `None` when it has none yet.
/// A cache-busting query avoids a stale Cloudflare response after a skin
/// upload.
pub async fn fetch_skin_by_xuid(xuid: u64) -> Option<Skin> {
    static CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    let client = CLIENT
        .get_or_init(|| {
            let tls = crate::auth::tls_config().ok()?;
            reqwest::Client::builder()
                .tls_backend_preconfigured(tls)
                .timeout(Duration::from_secs(5))
                .build()
                .ok()
        })
        .as_ref()?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let response = match client
        .get(format!("{SKIN_API_URL}/{xuid}?cachebust={nonce}"))
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            log::debug!("floodgate: skin api for xuid {xuid} failed: {error}");
            return None;
        }
    };
    if !response.status().is_success() {
        log::debug!(
            "floodgate: skin api for xuid {xuid} answered {}",
            response.status()
        );
        return None;
    }
    let json: Value = response.json().await.ok()?;
    let value = json.get("value")?.as_str()?;
    let signature = json.get("signature")?.as_str()?;
    if value.is_empty() || signature.is_empty() {
        return None;
    }
    Some(Skin {
        value: value.to_owned(),
        signature: signature.to_owned(),
    })
}

/// Starts fetching a Bedrock player's skin from whichever sources are
/// available, delivering skins to the returned channel as they arrive.
/// Both sources run so a fast cached API answer is not hidden behind a slow
/// WebSocket and a fresh upload replaces a stale cached one.
pub fn spawn_skin_fetch(
    subscription: Option<SkinSubscription>,
    xuid: Option<u64>,
) -> Option<mpsc::UnboundedReceiver<Skin>> {
    if subscription.is_none() && xuid.is_none() {
        return None;
    }
    let (tx, rx) = mpsc::unbounded_channel();
    if let Some(subscription) = subscription {
        let tx = tx.clone();
        tokio::spawn(async move {
            let skin = tokio::time::timeout(
                SKIN_TIMEOUT,
                fetch_skin(subscription.subscribe_id, &subscription.verify_code),
            )
            .await
            .ok()
            .flatten();
            if let Some(skin) = skin {
                log::info!(
                    "floodgate: received uploaded skin for subscription {}",
                    subscription.subscribe_id
                );
                let _ = tx.send(skin);
            }
        });
    }
    if let Some(xuid) = xuid {
        tokio::spawn(async move { poll_skin_api(xuid, tx).await });
    }
    Some(rx)
}

/// Polls the global API by xuid. Retries until a skin exists (a first join
/// uploads it after login), then checks a couple of times more so a skin
/// uploaded for this login replaces a stale cached one.
async fn poll_skin_api(xuid: u64, tx: mpsc::UnboundedSender<Skin>) {
    const RETRY: Duration = Duration::from_millis(400);
    const REFRESH_CHECKS: u8 = 2;
    const REFRESH_DELAY: Duration = Duration::from_millis(1200);
    let deadline = tokio::time::Instant::now() + SKIN_TIMEOUT;
    let mut last: Option<Skin> = None;
    let mut refresh_left = REFRESH_CHECKS;
    loop {
        if tx.is_closed() {
            return;
        }
        match fetch_skin_by_xuid(xuid).await {
            Some(skin) => {
                if last.as_ref() != Some(&skin) {
                    last = Some(skin.clone());
                    log::info!("floodgate: received skin by xuid {xuid}");
                    if tx.send(skin).is_err() {
                        return;
                    }
                }
                if refresh_left == 0 {
                    return;
                }
                refresh_left -= 1;
                tokio::time::sleep(REFRESH_DELAY).await;
            }
            None => {
                if tokio::time::Instant::now() >= deadline {
                    return;
                }
                tokio::time::sleep(RETRY).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> Key {
        Key([7u8; 16])
    }

    #[tuff_core::watchdog]
    #[test]
    fn version_detects_the_header() {
        assert_eq!(version("^Floodgate^>rest"), Some(0));
        assert_eq!(version("^Floodgate^?"), Some(1));
        assert_eq!(version("localhost"), None);
        assert_eq!(version("^Floodgate^"), None);
    }

    #[tuff_core::watchdog]
    #[test]
    fn separate_finds_the_part_among_the_hostname() {
        let (part, version) = separate("play.example.com\0^Floodgate^>abc");
        assert_eq!(part, Some("^Floodgate^>abc"));
        assert_eq!(version, Some(0));
        assert_eq!(separate("play.example.com").0, None);
        assert!(is_bedrock_handshake("play.example.com\0^Floodgate^>abc"));
        assert!(!is_bedrock_handshake("play.example.com"));
    }

    #[tuff_core::watchdog]
    #[test]
    fn detects_floodgate_uuids_and_handshakes() {
        let floodgate = 0x0000_0000_0000_0000_0009_01f1_b2c3_d4e5u128;
        let java = 0x069a_79f4_44e9_4726_a5be_fca9_0e38_aaf5u128;
        assert!(is_floodgate_uuid(floodgate));
        assert!(!is_floodgate_uuid(java));
        assert!(is_bedrock_player("play.example.com", floodgate));
        assert!(!is_bedrock_player("play.example.com", java));
        assert!(is_bedrock_player("play.example.com\0^Floodgate^>abc", java));
        assert_eq!(floodgate_xuid(floodgate), Some(0x0009_01f1_b2c3_d4e5));
        assert_eq!(floodgate_xuid(java), None);
        assert_eq!(floodgate_xuid(0), None);
    }

    #[tuff_core::watchdog]
    #[test]
    fn reads_the_skin_subscription_from_the_handshake() {
        let key = key();
        let data = "1.0\0Steve\0123\07\0en_US\00\00\0127.0.0.1\0null\01\042\0code";
        let encrypted = String::from_utf8(encrypt(&key, data)).unwrap();
        let address = format!("play.example.com\0{encrypted}");
        let subscription = skin_subscription(&key, &address).unwrap();
        assert_eq!(subscription.subscribe_id, 42);
        assert_eq!(subscription.verify_code, "code");

        let unsubscribed = "1.0\0Steve\0123\07\0en_US\00\00\0127.0.0.1\0null\01\0-1\0null";
        let encrypted = String::from_utf8(encrypt(&key, unsubscribed)).unwrap();
        let address = format!("play.example.com\0{encrypted}");
        assert_eq!(skin_subscription(&key, &address), None);
        assert_eq!(skin_subscription(&key, "play.example.com"), None);
    }

    #[tuff_core::watchdog]
    #[test]
    fn decrypt_roundtrips() {
        let key = key();
        let data = "1.0\0Steve\0123\07\0en_US\00\00\0127.0.0.1\0null\01\042\0code";
        let encrypted = encrypt(&key, data);
        let text = String::from_utf8(encrypted).unwrap();
        assert_eq!(decrypt(&key, &text).unwrap(), data);
    }

    #[tuff_core::watchdog]
    #[test]
    fn decrypt_rejects_a_wrong_key() {
        let encrypted = encrypt(&key(), "x");
        let text = String::from_utf8(encrypted).unwrap();
        assert!(decrypt(&Key([9u8; 16]), &text).is_err());
    }

    #[tuff_core::watchdog]
    #[test]
    fn parses_bedrock_data() {
        let data = "1.0\0Steve\0123\07\0en_US\00\00\0127.0.0.1\0null\01\042\0code";
        let parsed = BedrockData::parse(data).unwrap();
        assert_eq!(parsed.username, "Steve");
        assert_eq!(parsed.xuid, "123");
        assert_eq!(parsed.subscribe_id, 42);
        assert_eq!(parsed.verify_code, "code");
        assert_eq!(parsed.linked_player, None);
        assert!(parsed.from_proxy);
        assert!(BedrockData::parse("too\0few").is_none());
    }
}
