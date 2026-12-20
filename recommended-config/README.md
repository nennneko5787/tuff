# 推奨設定（tuff / server.properties）

実際の `../tuff.properties` と `../server.properties` には反映済みです。
このフォルダのファイルは**差分（上書き用）**なので、丸ごと置き換えずに該当するキーの値だけを反映してください。

秘密情報（Velocity の secret、Discord bot token など）は意図的に含めていません。

## ファイル

- `tuff.recommended.properties`: tuff 側の推奨値
- `server.recommended.properties`: server.properties 側の推奨値

## 主な目的

### ロールバック対策
- `tuff.items.conservationChecks=false` / `tuff.items.conservationKick=false`
  - アイテム保存チェックの誤検知でプレイヤーやリージョンが隔離され、切断・巻き戻りが起きるのを防ぐ。
  - アイテム複製対策も実質オフになるため、tuff 側の修正後は必要に応じて戻す。
- `tuff.anticheat.login.enabled=false`
  - ロールバック後の即再接続をログインスロットルが拒否しないようにする。
- `tuff.anticheat.enabled=false` / `tuff.anticheat.enforce=false`（既存の推奨値）
  - tuff 独自の anti-cheat による setback を無効化。
- `allow-flight=true`（既存の推奨値）
  - 飛行判定によるキック・巻き戻りを避ける。

### パフォーマンス
- `tuff.antiXray.maxY=64`
  - 321 はワールド最高Yを超えており、全層を隠す重い設定だった。デフォルトの64に戻す。
- `tuff.world.scheduledTicks.maxBlockPerTick=8192`
- `tuff.world.scheduledTicks.maxFluidPerTick=8192`
  - 赤石・流体のラグマシンで1ティックの処理が詰まるのを抑える。
- `tuff.hoppers.tickRate=8` + `tuff.hoppers.transferTicks=1`
  - ホッパー処理を1/8に間引きつつ、搬送速度はバニラ相当（8ティック/アイテム）にする。
- `tuff.mobs.crowd.enabled=true`
  - 高密度 mob 地域の押し合い・AI更新を軽量化する（閾値は1500）。
- `tuff.world.entityCaps.*` をデフォルト値に戻す
  - 半減設定ではチャンク保存/読み込み時にアイテム・矢・経験値オーブが黙って削除されるため。
- `tuff.plugins.wasm.memoryLimitMegabytes=256`（デフォルト64）
  - Lua プラグインの wasm メモリ上限。64 MiB 超過・OOM による `wasm unreachable` trap と自動アンロードを避ける。
  - 変更後はプラグインを reload（またはサーバー再起動）する。既に読み込まれたインスタンスの上限は変わらない。
- `entity-broadcast-range-percentage=80`
  - 遠距離エンティティの同期負荷を軽減。
- `max-chained-neighbor-updates=100000`
  - 大規模な更新カスケードを抑制。
- `pre-login-max-connections-per-ip=128`
  - Velocity 経由では全員がプロキシIPに見えるため、同時ログイン時の詰まりを防ぐ。
  - **この項目はサーバー再起動後に反映**。

## 反映方法

1. サーバーを止めるか、必要ならバックアップを取る。
2. `tuff.recommended.properties` の値を `../tuff.properties` に反映。
3. `server.recommended.properties` の値を `../server.properties` に反映。
4. サーバーを再起動する（`pre-login-max-connections-per-ip` のため）。

## セキュリティ

`../tuff.properties` に Discord bot token と Velocity forwarding secret が平文で入っています。
これらはローテーションし、Velocity secret は `tuff.proxy.velocity.secretFile` に移すことを推奨します。
