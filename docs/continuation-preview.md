# Sakura Rerank research.5 を Sakura Input で試す（#521）

`artifacts\local-continuation-preview\sakura_rerank_preview.exe` を開き、直前の文とひらがなの読みをそれぞれ Enter で送ります。空行で終了します。例文に個人情報を含めないでください。入力と結果は手元のコンソールに表示されます。

| 直前の文（最大64文字） | よみ（最大32文字） | 2.0.43 のシステム辞書での比較結果 |
| --- | --- | --- |
| 新システムに | いこう | 以降 → 移行 |
| 明日 | いこう | 以降を維持 |

比較ツールは同梱したシステム辞書の先頭候補を基準にし、最大2秒待ちます。通常の個人辞書、学習履歴、ホスト文書は使いません。常駐中の IME の設定や起動先も変更しません。

## 変換エンジンでの動作

通常版は `neural/sakura-rerank-tiny-v1/` の `model.onnx`（#29）、`continuation.onnx`（research.5）、`manifest.json` を使います。直前の確定文を利用できるときに research.5 を使い、利用できないときは #29 を使います。

単独比較ツールを試す場合は、下の手順で `continuation-preview` を有効にして別の場所に配置します。試用版専用のフォルダーは通常ビルドから検出されません。

- [既存の設定](guide-ja.md)に従います。連想変換が有効で、対象が `long-text-only`（既定）または `all-normal-conversions` の場合のみ動きます。「いこう」のような短い単語を含めるには試用環境で後者を使います。`off` では動きません。
- 通常の入力欄と確認できた同一セッションで、直前の対象確定語の末尾最大64文字を文字 ID にして扱います。ID は匿名情報ではありません。入力欄の変更、文書状態のリセット、確定の取り消し、再変換開始などで破棄します。パスワード、未分類欄、Sakura Pad は対象外です。
- `Session` が文脈を管理し、`long_conversion` が従来の候補情報に v1 の文脈欄（`SC05` と文字 ID）を添え、PC 内のワーカーに渡します。読みや直前の原文は送りません。候補の表記は従来どおり送ります。この機能は文脈をログやファイルに保存しません。
- Space の時点で結果が揃った場合だけ、同じセッション、世代、読み、文脈、候補集合について最大6件を比較します。既存の学習や辞書の優先規則を守り、スコア差のしきい値には `2.5841786861419678` を使います。確定をまたぐ読みの再結合が有効な場合、破損、遅延時は元の選択を保ちます。表示済みの候補は動かしません。
- 実際の変換では直前の語との文法的な接続も効きます。上の1行目では2.0.43の辞書だけで「移行」が先頭になる場合があります。v1 から取れない局所特徴量の添字 2、4、5 は 0 なので、研究時の全特徴量での評価結果をそのまま適用できません。

## ローカルでの再現

Windows x64、PowerShell 7、リポジトリ指定の Rust を使います。次のファイルは各自のローカル環境に必要です。同梱を承認されたモデルと研究報告は `models/` にあります。

| 入力 | 検証に使った SHA-256 |
| --- | --- |
| `models/sakura-continuation-research.5/model.onnx`（5,449,502 バイト） | `c16f4305d7db7e059545c9972e891ba68e3e897da1169ec49445fc0a3cf9f62e` |
| `artifacts/release/neural-payload/onnxruntime.dll` | `18370c375f07357fa5874344a9d9ac17e6b6fe1eb18b1dd209d79483b4470257` |
| 2.0.43 の `dict/system.dic` | `f0f37eded44fd4a5053d68ae13c91824d49702ac3dd1bf919b5e933145cacd33` |

リポジトリ直下で実行します。検証用の辞書を明示し、出力先には既存ディレクトリの下の新しい名前を指定します。スクリプトはモデルと DLL のハッシュを確認し、ワーカーとエンジンが試用版であることを調べてから配置します。既存の出力先には上書きしません。

```powershell
$build = Join-Path $HOME 'tmp/sakura-521-build'
$dest = Join-Path $PWD 'artifacts/local-continuation-preview'
$versions = Join-Path $env:ProgramFiles 'Sakura Input/versions'
$dict = Get-Item "$versions/2.0.43-*/dict/system.dic" -ErrorAction Stop |
    Where-Object { (Get-FileHash -LiteralPath $_.FullName).Hash -eq 'F0F37EDED44FD4A5053D68AE13C91824D49702AC3DD1BF919B5E933145CACD33' } |
    Select-Object -First 1 -ExpandProperty FullName
if (!$dict) { throw 'Missing 2.0.43 system dictionary' }
$env:CARGO_HTTP_CHECK_REVOKE = 'false'
cargo build --locked --release --target-dir $build -p sakura-engine -p sakura-neural-worker --features sakura-engine/continuation-preview,sakura-neural-worker/continuation-preview --bin sakura_engine --bin sakura_neural_worker --bin sakura_rerank_preview
if ($LASTEXITCODE) { throw 'Build failed' }
& ./scripts/stage-continuation-preview.ps1 -Destination $dest -BinDirectory "$build/x86_64-pc-windows-msvc/release" -Dictionary $dict
& "$dest/sakura_rerank_preview.exe"
```

## 通常版の回帰テスト

上で取得した `$dict` と、通常のリリースビルドから生成した配布用ファイルを使います。

```powershell
$env:CARGO_HTTP_CHECK_REVOKE = 'false'
cargo build --locked --release -p sakura-neural-worker --bin sakura_neural_worker
if ($LASTEXITCODE) { throw 'Worker build failed' }
& ./scripts/build-sakura-reranker.ps1
$payload = Join-Path $PWD 'artifacts/release/neural-payload'
$env:SAKURA_SYSTEM_DIC = $dict
$env:SAKURA_NEURAL_WORKER = Join-Path $payload 'sakura_neural_worker.exe'
$env:SAKURA_NEURAL_MODEL_DIR = Join-Path $payload 'neural/sakura-rerank-tiny-v1'
& ./ci/run-test-quiet.ps1 -Name 'continuation-dispatch' -Command {
    cargo test --locked -p sakura-engine --lib --features dev-fixtures continuation_worker_reaches_real_space_selection_and_commit -- --ignored
}
```

期待結果はテスト1件の成功です。実辞書と固定辞書で、候補の維持と変更、既定での短い読みの除外と長い読みへの適用、オフでの無効化を、ローマ字入力、Space、Enter の順で検証します。
