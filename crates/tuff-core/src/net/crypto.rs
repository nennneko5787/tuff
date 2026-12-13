//! Protocol encryption and authentication primitives for the 26.4 login
//! handshake: X25519 key agreement, HKDF-SHA256 session keys, the HMAC
//! integrity/auth digests, and the AES-128/CFB8 stream ciphers.

use aes::Aes128;
use anyhow::{Context, bail, ensure};
use bytes::Bytes;
use cfb8::cipher::inout::InOutBuf;
use cfb8::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use x25519_dalek::{PublicKey, StaticSecret};

use crate::protocol::PROTOCOL_VERSION;

/// AES-128 key and IV length.
pub const STREAM_KEY_LEN: usize = 16;
/// The signature the client sends is the HMAC-SHA256 integrity digest.
pub const SIGNATURE_LEN: usize = 32;
/// X.509 `SubjectPublicKeyInfo` wrapping for a raw X25519 key:
/// `SEQUENCE { SEQUENCE { OID 1.3.101.110 }, BIT STRING (32 bytes) }`.
const X25519_DER_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x6e, 0x03, 0x21, 0x00,
];
/// The fixed HKDF extract salt after the per-login salt, from
/// `SessionKeyExchange.SALT` (three big-endian longs).
const HKDF_SALT: [u8; 24] = [
    0x2c, 0x57, 0xd3, 0x11, 0xd9, 0xda, 0xf2, 0x87, 0x73, 0x38, 0x2f, 0x89, 0x2c, 0x0a, 0x48, 0xfc,
    0x5e, 0x4a, 0xc3, 0x55, 0x53, 0x3c, 0x9a, 0x90,
];

/// The server's X25519 keypair, shared through an `Arc`.
pub struct ServerKeys {
    secret: StaticSecret,
    public_der: Bytes,
}

impl ServerKeys {
    pub fn generate() -> Self {
        let secret = StaticSecret::random_from_rng(rand::rngs::OsRng);
        let public = PublicKey::from(&secret);
        Self {
            secret,
            public_der: public_der(&public),
        }
    }

    /// The public key as ASN.1 DER SubjectPublicKeyInfo.
    pub fn public_der(&self) -> &Bytes {
        &self.public_der
    }

    /// Derives the session keys and digests from the client's DER public key.
    pub fn session(
        &self,
        client_der: &[u8],
        salt: i64,
        client_name: &str,
    ) -> anyhow::Result<SessionKeys> {
        let client = parse_public_der(client_der)?;
        let shared = self.secret.diffie_hellman(&client);
        derive(
            shared.as_bytes(),
            salt,
            self.public_der.as_ref(),
            client_der,
            client_name,
        )
    }
}

pub struct SessionKeys {
    pub server_to_client_key: [u8; STREAM_KEY_LEN],
    pub client_to_server_key: [u8; STREAM_KEY_LEN],
    pub server_to_client_iv: [u8; STREAM_KEY_LEN],
    pub client_to_server_iv: [u8; STREAM_KEY_LEN],
    /// The digest sent to the session server (`hasJoined`).
    pub authentication_digest: String,
    /// The HMAC the client signs the key exchange with.
    pub integrity_digest: [u8; SIGNATURE_LEN],
}

impl SessionKeys {
    /// The client side of the handshake: derives the same session keys from
    /// a caller-chosen X25519 secret. Returns the client's DER public key
    /// and the keys. Used by clients, tests, and proxies.
    pub fn client(
        secret: [u8; 32],
        server_der: &[u8],
        salt: i64,
        client_name: &str,
    ) -> anyhow::Result<(Bytes, Self)> {
        let secret = StaticSecret::from(secret);
        let public = PublicKey::from(&secret);
        let client_der = public_der(&public);
        let server = parse_public_der(server_der)?;
        let shared = secret.diffie_hellman(&server);
        let keys = derive(
            shared.as_bytes(),
            salt,
            server_der,
            &client_der,
            client_name,
        )?;
        Ok((client_der, keys))
    }
}

fn public_der(public: &PublicKey) -> Bytes {
    let mut der = Vec::with_capacity(X25519_DER_PREFIX.len() + 32);
    der.extend_from_slice(&X25519_DER_PREFIX);
    der.extend_from_slice(public.as_bytes());
    Bytes::from(der)
}

fn parse_public_der(der: &[u8]) -> anyhow::Result<PublicKey> {
    let raw = der
        .strip_prefix(&X25519_DER_PREFIX)
        .context("client key is not an X25519 SubjectPublicKeyInfo")?;
    let bytes: [u8; 32] = raw
        .try_into()
        .map_err(|_| anyhow::anyhow!("X25519 public key must be 32 bytes"))?;
    Ok(PublicKey::from(bytes))
}

fn derive(
    shared_secret: &[u8; 32],
    salt: i64,
    server_der: &[u8],
    client_der: &[u8],
    client_name: &str,
) -> anyhow::Result<SessionKeys> {
    let mut extract_salt = Vec::with_capacity(8 + HKDF_SALT.len());
    extract_salt.extend_from_slice(&salt.to_be_bytes());
    extract_salt.extend_from_slice(&HKDF_SALT);
    let hkdf = Hkdf::<Sha256>::new(Some(&extract_salt), shared_secret);

    let connection = format!("a=server;b={client_name};protocol={PROTOCOL_VERSION}");
    let auth = format!("a=server;b={client_name}");
    let mut server_to_client_key = [0u8; STREAM_KEY_LEN];
    let mut client_to_server_key = [0u8; STREAM_KEY_LEN];
    let mut authentication_key = [0u8; 32];
    let mut integrity_key = [0u8; 32];
    hkdf.expand(
        format!("a_to_b;{connection}").as_bytes(),
        &mut server_to_client_key,
    )
    .map_err(|_| anyhow::anyhow!("HKDF output too long"))?;
    hkdf.expand(
        format!("b_to_a;{connection}").as_bytes(),
        &mut client_to_server_key,
    )
    .map_err(|_| anyhow::anyhow!("HKDF output too long"))?;
    hkdf.expand(
        format!("authenticate;{auth}").as_bytes(),
        &mut authentication_key,
    )
    .map_err(|_| anyhow::anyhow!("HKDF output too long"))?;
    hkdf.expand(format!("verify;{auth}").as_bytes(), &mut integrity_key)
        .map_err(|_| anyhow::anyhow!("HKDF output too long"))?;

    let authentication_digest = {
        let mut mac = Hmac::<Sha256>::new_from_slice(&authentication_key)
            .map_err(|_| anyhow::anyhow!("bad HMAC key"))?;
        mac.update(server_der);
        mac.update(b"+");
        mac.update(client_der);
        let digest = mac.finalize().into_bytes();
        base32_hex(&digest[..25])
    };

    let integrity_digest = {
        let mut mac = Hmac::<Sha256>::new_from_slice(&integrity_key)
            .map_err(|_| anyhow::anyhow!("bad HMAC key"))?;
        mac.update(&PROTOCOL_VERSION.to_be_bytes());
        mac.update(b"+");
        mac.update(&salt.to_be_bytes());
        mac.update(b"+");
        mac.update(&[1]); // authentication requested
        mac.update(b"+");
        mac.update(b"server");
        mac.update(b"+");
        mac.update(server_der);
        mac.update(b"+");
        mac.update(client_name.as_bytes());
        mac.update(b"+");
        mac.update(client_der);
        mac.finalize().into_bytes().into()
    };

    let (server_to_client_iv, client_to_server_iv) = iv_pair(&integrity_digest);

    Ok(SessionKeys {
        server_to_client_key,
        client_to_server_key,
        server_to_client_iv,
        client_to_server_iv,
        authentication_digest,
        integrity_digest,
    })
}

/// Apache Commons Codec's Base32 with the hex alphabet (`0-9A-V`).
fn base32_hex(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHIJKLMNOPQRSTUV";
    let mut out = String::with_capacity(bytes.len().div_ceil(5) * 8);
    let mut buffer = 0u64;
    let mut bits = 0u32;
    for &byte in bytes {
        buffer = (buffer << 8) | u64::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((buffer >> bits) & 0x1f) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((buffer << (5 - bits)) & 0x1f) as usize] as char);
    }
    out
}

/// The two stream IVs the server derives from the integrity digest: Java
/// `Random` seeded with `Arrays.hashCode(digest)`, then two `nextBytes(16)`.
fn iv_pair(integrity_digest: &[u8; SIGNATURE_LEN]) -> ([u8; STREAM_KEY_LEN], [u8; STREAM_KEY_LEN]) {
    let mut random = JavaRandom::new(i64::from(java_arrays_hash(integrity_digest)));
    let mut server_to_client = [0u8; STREAM_KEY_LEN];
    let mut client_to_server = [0u8; STREAM_KEY_LEN];
    random.next_bytes(&mut server_to_client);
    random.next_bytes(&mut client_to_server);
    (server_to_client, client_to_server)
}

fn java_arrays_hash(bytes: &[u8]) -> i32 {
    let mut hash = 1i32;
    for &byte in bytes {
        hash = hash.wrapping_mul(31).wrapping_add(i32::from(byte as i8));
    }
    hash
}

/// Java's `java.util.Random` (48-bit LCG), just enough for `nextBytes`.
struct JavaRandom {
    seed: u64,
}

impl JavaRandom {
    const MULTIPLIER: u64 = 0x0005_deec_e66d;
    const ADDEND: u64 = 0x0b;
    const MASK: u64 = (1 << 48) - 1;

    fn new(seed: i64) -> Self {
        Self {
            seed: ((seed as u64) ^ Self::MULTIPLIER) & Self::MASK,
        }
    }

    fn next(&mut self, bits: u32) -> u32 {
        self.seed = self
            .seed
            .wrapping_mul(Self::MULTIPLIER)
            .wrapping_add(Self::ADDEND)
            & Self::MASK;
        (self.seed >> (48 - bits)) as u32
    }

    fn next_int(&mut self) -> i32 {
        self.next(32) as i32
    }

    fn next_bytes(&mut self, out: &mut [u8]) {
        let mut index = 0;
        while index < out.len() {
            let mut random = self.next_int();
            let count = (out.len() - index).min(4);
            for _ in 0..count {
                out[index] = random as u8;
                index += 1;
                random >>= 8;
            }
        }
    }
}

/// Stateful AES-128/CFB8 stream cipher for both directions of a connection.
pub struct ProtocolCipher {
    encryptor: cfb8::Encryptor<Aes128>,
    decryptor: cfb8::Decryptor<Aes128>,
}

impl ProtocolCipher {
    pub fn new(
        encrypt_key: &[u8; STREAM_KEY_LEN],
        encrypt_iv: &[u8; STREAM_KEY_LEN],
        decrypt_key: &[u8; STREAM_KEY_LEN],
        decrypt_iv: &[u8; STREAM_KEY_LEN],
    ) -> Self {
        Self {
            encryptor: cfb8::Encryptor::new(encrypt_key.into(), encrypt_iv.into()),
            decryptor: cfb8::Decryptor::new(decrypt_key.into(), decrypt_iv.into()),
        }
    }

    pub fn encrypt_in_place(&mut self, data: &mut [u8]) {
        let (blocks, _) = InOutBuf::from(data).into_chunks();
        self.encryptor.encrypt_blocks_inout_mut(blocks);
    }

    pub fn decrypt_in_place(&mut self, data: &mut [u8]) {
        let (blocks, _) = InOutBuf::from(data).into_chunks();
        self.decryptor.decrypt_blocks_inout_mut(blocks);
    }

    /// Separates the two directions so reads and writes can run on different tasks.
    pub fn split(self) -> (Encryptor, Decryptor) {
        (Encryptor(self.encryptor), Decryptor(self.decryptor))
    }
}

pub struct Encryptor(cfb8::Encryptor<Aes128>);

impl Encryptor {
    pub fn encrypt_in_place(&mut self, data: &mut [u8]) {
        let (blocks, _) = InOutBuf::from(data).into_chunks();
        self.0.encrypt_blocks_inout_mut(blocks);
    }
}

pub struct Decryptor(cfb8::Decryptor<Aes128>);

impl Decryptor {
    pub fn decrypt_in_place(&mut self, data: &mut [u8]) {
        let (blocks, _) = InOutBuf::from(data).into_chunks();
        self.0.decrypt_blocks_inout_mut(blocks);
    }
}

/// Rejects a client signature that does not match the derived integrity
/// digest, with a constant-time comparison.
pub fn verify_signature(expected: &[u8; SIGNATURE_LEN], received: &[u8]) -> anyhow::Result<()> {
    ensure!(
        received.len() == SIGNATURE_LEN,
        "signature must be {SIGNATURE_LEN} bytes"
    );
    let mut difference = 0u8;
    for (a, b) in expected.iter().zip(received) {
        difference |= a ^ b;
    }
    if difference != 0 {
        bail!("signature mismatch");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tuff_core::watchdog]
    #[test]
    fn java_random_matches_the_jdk() {
        let mut random = JavaRandom::new(42);
        assert_eq!(random.next_int(), -1170105035);

        let digest = std::array::from_fn(|i| (i as i32 * 7 - 100) as u8);
        assert_eq!(java_arrays_hash(&digest), 286_987_377);
        let (first, second) = iv_pair(&digest);
        assert_eq!(
            first,
            [
                0xe7, 0xc9, 0x65, 0xb2, 0xd5, 0x0a, 0x79, 0x47, 0x11, 0x55, 0x0c, 0xa0, 0xe4, 0xe6,
                0xa4, 0x0d
            ]
        );
        assert_eq!(
            second,
            [
                0x92, 0x23, 0x31, 0x1d, 0x7e, 0x86, 0xef, 0x5b, 0x2e, 0x69, 0xca, 0xe1, 0xfc, 0x74,
                0xba, 0x0b
            ]
        );
    }

    #[tuff_core::watchdog]
    #[test]
    fn x25519_der_and_shared_secret_roundtrip() {
        let server = ServerKeys::generate();
        let client_secret = StaticSecret::from([9u8; 32]);
        let client_public = PublicKey::from(&client_secret);
        let client_der = public_der(&client_public);
        let session = server.session(&client_der, 1234, "Notch").unwrap();

        let client_shared =
            client_secret.diffie_hellman(&parse_public_der(server.public_der()).unwrap());
        let expected = derive(
            client_shared.as_bytes(),
            1234,
            server.public_der(),
            &client_der,
            "Notch",
        )
        .unwrap();
        assert_eq!(session.server_to_client_key, expected.server_to_client_key);
        assert_eq!(session.client_to_server_key, expected.client_to_server_key);
        assert_eq!(session.integrity_digest, expected.integrity_digest);
        assert_eq!(session.authentication_digest.len(), 40);
    }

    #[tuff_core::watchdog]
    #[test]
    fn session_keys_match_the_jdk_vector() {
        fn unhex(text: &str) -> Vec<u8> {
            let bytes = text.as_bytes();
            (0..bytes.len())
                .step_by(2)
                .map(|i| {
                    u8::from_str_radix(std::str::from_utf8(&bytes[i..i + 2]).unwrap(), 16).unwrap()
                })
                .collect()
        }
        let server_der = unhex(
            "302a300506032b656e0321005e8582b20119b38cca699e901ba936c33a232279a0e4f2168f4f24853cba9716",
        );
        let client_der = unhex(
            "302a300506032b656e03210067a9d3f0765fd320970f9495df1c9db83ddd5a12b763437e34f22d3012816a30",
        );
        let client_private: [u8; 32] =
            unhex("06b51fabaa530242604726db31e53e8308d581fdd5ec587e78c4742e5122b65e")
                .try_into()
                .unwrap();
        let (der, keys) = SessionKeys::client(client_private, &server_der, 1234, "Notch").unwrap();
        assert_eq!(der.as_ref(), client_der);
        assert_eq!(
            keys.authentication_digest,
            "DE3D42UV258DD13U28N05DS5RK2PKCG6C7O09PA2"
        );
        let integrity: [u8; 32] =
            unhex("538b1788396211281604b4055470a06f48cb720067e57ede670f83d885999973")
                .try_into()
                .unwrap();
        let a2b: [u8; 16] = unhex("1502594e0bfc7a0b6580f735b2cb5f9b")
            .try_into()
            .unwrap();
        let b2a: [u8; 16] = unhex("81944bbed30277aee8996be7cd5e7ae2")
            .try_into()
            .unwrap();
        assert_eq!(keys.integrity_digest, integrity);
        assert_eq!(keys.server_to_client_key, a2b);
        assert_eq!(keys.client_to_server_key, b2a);
    }

    #[tuff_core::watchdog]
    #[test]
    fn cfb8_is_stateful_across_chunks() {
        let key = [7u8; STREAM_KEY_LEN];
        let iv = [3u8; STREAM_KEY_LEN];
        let plaintext: Vec<u8> = (0..=255).collect();

        let mut whole = plaintext.clone();
        ProtocolCipher::new(&key, &iv, &key, &iv).encrypt_in_place(&mut whole);

        for chunk_size in [1, 7, 100] {
            let mut cipher = ProtocolCipher::new(&key, &iv, &key, &iv);
            let mut chunked = plaintext.clone();
            for chunk in chunked.chunks_mut(chunk_size) {
                cipher.encrypt_in_place(chunk);
            }
            assert_eq!(chunked, whole, "chunk size {chunk_size}");
        }

        let mut cipher = ProtocolCipher::new(&key, &iv, &key, &iv);
        for chunk in whole.chunks_mut(13) {
            cipher.decrypt_in_place(chunk);
        }
        assert_eq!(whole, plaintext);
    }
}
