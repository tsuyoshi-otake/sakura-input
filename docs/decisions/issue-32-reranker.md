## Issue #32 Sakura-Rerank-Tiny-v1 統合（1.0.5同梱準備中）

旧DeBERTa Tinyのruntimeとinstaller opt-in経路はowner指示で除去した。現在の任意rerankerは、自作の `Sakura-Rerank-Tiny-v1-research-prototype` だけを対象とする。2026-08-14にownerがMITライセンスでの配布と通常installerへの同梱を明示承認したため、1.0.5ではモデル、worker、ONNX Runtimeを同梱し、既定の`LongTextOnly` scopeで有効にする。既存設定が明示的に`off`なら上書きしない。研究時点のGate A未通過とfinal holdout未使用は変更せず、品質gate合格とは表現しない。

### Issue #440: #29 蒸留モデルと確信度ゲートへの差し替え

- 同梱モデルを `Sakura-Rerank-Tiny-v1-issue29-distilled`（sakura-rerank Issue #29 の最終student、FP32 SHA-256 `a58ebea1…`、model contract v2）へ替える。研究manifestは #29 report（`reports/issue-29-distill-gate.json`、v0.1.0-research.3、SHA-256 `42fbc5af…`）のバイト複製である。配置directory名 `neural/sakura-rerank-tiny-v1/` は変えない。
- 判断の根拠は sakura-rerank の dev 参照（1,788行、Gate A未通過のAI教師ラベル、独立Testではない）。製品と同じ入力に揃えると、出荷中v1は正解1,630・誤置換14、#29＋ゲートは正解1,611・誤置換3だった（片方だけ正解36対17、exact McNemar p=0.013）。精度向上ではなく、誤置換を減らす安全側への交換として扱う。v1の保護選択はdevで再現できないため、v1の実際の誤置換はこれより少ない可能性がある。
- 選択規則: 保護evidence groupの規則でモデル候補を選んだ後、ローカル選択（`preferred`）とのlogit差がf64で1.7を超えるときだけ置き換える。閾値は `sakura_rerank_proto::Selection::LOCAL_OVERRIDE_MARGIN` が唯一の定義で、runtime manifestの `selection` が一致しなければworkerはfail closedする。
- MIT配布・installer同梱・既定 `LongTextOnly` での有効化は、このモデルについて、v1の承認を流用せず、ownerが2026-11-07に改めて承認した。

### Issue #521 で research.5 を通常版に追加

- 2026-12-18 にオーナーが seed 20260814 の学習済み ONNX（SHA-256 `c16f4305…`）の MIT 配布、公開リポジトリへの収録、通常インストーラーへの同梱を承認。元の研究報告と品質評価は書き換えない。製品評価は #283 で継続する。
- 既定は「長い変換のみ」。オフ設定は維持する。連想変換が有効で通常の入力欄と確認できた同一セッションでは、直前の対象確定1回の末尾最大64文字を使う。文末、入力欄の変更、文書状態のリセット、確定取り消し、再変換、学習消去、無効化で破棄する。Sakura Pad の確定文やホスト文書は使わない。
- 14日分の履歴で、同じセッションと接続 ID が連続し、各確定間隔が30秒以内で、直前2回を比較できた Space 変換は286件。2.0.43 辞書、学習の時系列再生、候補上位6件、しきい値を固定すると、直前1回、直前2回、連続した末尾64文字の選択は全件同じで、確定との一致は各274件。既定の長い変換はこのうち10件のみ。生のモデル選択で1回から2回にすると一致への変更2件、不一致への変更3件。文脈を増やす根拠がなく、扱う情報を1回分に絞った。
- この比較はオフライン。確定は意図の正解ラベルではなく、未記録のカーソル移動、文書リセット、処理期限、ホストでの適用結果は再現できない。個別の入力例は残さない。

### 現在の実装境界

- TSF、engine、workerはRust。workerは `crates/sakura-neural-worker` の `sakura_neural_worker.exe` で、ONNX Runtime DLLとモデルをプロセス境界の外部artifactとして動的に読む。
- 同梱先は `neural/sakura-rerank-tiny-v1/{model.onnx,continuation.onnx,manifest.json}`。ワーカーが研究報告、サイズ、SHA-256、判定しきい値、MIT 配布承認を照合し、検証したバイト列から各セッションを作る。
- protocol v1 の文脈欄が空なら #29、`SC05` と文字 ID があれば research.5 を使う。モデルは1要求につき片方だけを実行する。スコア差は #29 で 1.7、research.5 で `continuation::CUTOFF`（2.5841786861419678）を超える必要がある。異なる文脈の結果は使わない。
- [モデルの取込手順](../../models/README.md)と[ローカル検証](../continuation-preview.md)を参照。

### プライバシーとフォールバックの不変条件

- 同一 PC 内で候補スナップショットと必要な文字 ID だけを渡す。文字 ID は匿名情報として扱わない。モデル用文脈はメモリ内に限定し、ログにも学習ストアにも保存しない。
- `Password`、`URL`、`Email`、`Digits`、未分類または未知の scope、`test_only` 入力は除外する。worker 不在、runtime/model/manifest の不備、検証失敗、timeout、異常応答では元順位を保持して fail closed する。
- UI は worker を待たず、候補を表示した後に非同期で並べ替えない。TSF/engine 本体の 15 MiB 予算と任意 worker のメモリは別境界であり、worker の実測値は未測定として扱う。

### 再開時の検証と未解決事項

- model-free unit test、実FP32 ONNXのprobeと2候補protocol v1 IPCは確認する。engineは候補fingerprintと順序を完全照合し、最強evidence group内の最大finite scoreを選び（同点は元の先頭順）、ローカル選択との差が各モデルのしきい値以下ならローカル選択を保持する。
- missing/malformed/stale/late/timeout/failed結果は必ず既存local rankingへfail closedする。候補表示後の並べ替え、学習・exact cache・ユーザー辞書優先順位の上書きは禁止する。
- Gate A/B、Windows CPU batch-one 10,000回以上のcold/warm latency、private working setは未完了の別工程であり、実モデルIPC成功やinstaller同梱を品質gate合格と表現しない。

このファイルは、別セッションでSakura Inputの作業を再開するAI／開発者向けの引き継ぎメモです。まずこのファイルと`README.md`を読み、必要に応じて`DESIGN.md`、`PLAN.md`、ユーザーが提示した`AGENTS.md`相当の指示を確認してください。
