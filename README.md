# Sakura Input

**コードと日本語の間を、自然につなぐIME。**

Sakura Input は、技術用語や英字を含む文章を書きやすくする Windows 11 向けの日本語入力システムです。IT 用語辞書を備え、ひらがなモードのまま製品名やコマンドを英字で入力できます。通常の変換と予測は PC 内で処理します。

[最新版をダウンロード](https://github.com/tsuyoshi-otake/sakura-input/releases/latest) · [ユーザーガイド](docs/guide-ja.md) · [診断と復旧](docs/guide-ja.md#7-診断と復旧) · [開発者向け](#開発者向け)

## インストール

**対応環境**　Windows 11 x64（ビルド 22000 以降）、AVX と SSSE3 対応の CPU、日本語の言語プロファイルが必要です。TSF 対応の 64 ビットアプリと 32 ビットアプリ（WOW64）で使えます。ARM64 ネイティブ版はありません。

1. [GitHub Releases](https://github.com/tsuyoshi-otake/sakura-input/releases/latest) から `sakura_setup.exe` と `release-manifest-v2.txt` をダウンロードします。
2. 保存先で PowerShell を開き、次の結果をマニフェストの `size`、`sha256` と照合します。

   ```powershell
   (Get-Item .\sakura_setup.exe).Length
   (Get-FileHash .\sakura_setup.exe -Algorithm SHA256).Hash.ToLowerInvariant()
   ```

   値が異なる場合は実行しないでください。署名済みの版ではファイルのプロパティでデジタル署名の有効性も確認します。未署名の版はリリースノートに **Authenticode 未署名** と明記されます。
3. `sakura_setup.exe` を実行し、管理者権限で `Program Files` 内にインストールします。
4. `Win`+`Space` で「Sakura Input」を選びます。表示されない場合は、使うアプリを開き直してください。それでも見つからなければ、サインアウトして再度サインインします。

このページには開発中の変更も含みます。インストールした版の説明は `versions\<version>-<build-id>\docs` 内の `README-ja.md` と `guide-ja.md` で読めます。

## 基本操作

メモ帳でひらがなモードにして `nihongo` と入力します。`Space` で「日本語」を選び、`Enter` で確定します。既定の Microsoft IME 方式では、次のキーが使えます。

| 操作 | キー |
| --- | --- |
| IME のオン／オフ | `半角/全角`（US 配列は `Alt`+`` ` ``） |
| 変換を始める・次の候補へ進む | `Space` |
| 前の候補へ戻る | `Shift`+`Space` |
| 予測候補を選ぶ | `Tab`／`Shift`+`Tab` または `↓`／`↑` |
| 確定・取り消し | `Enter`／`Esc` |
| 確定直後に元に戻す | `Ctrl`+`Backspace` |
| ひらがな・全角カタカナ・半角カタカナ | `F6`／`F7`／`F8` |
| 全角英数・半角英数 | `F9`／`F10` |

**英字を続けて入力する**　ひらがなモードで `Shift`+`G` を押し、`Shift` を離して `it` と打つと、`Git` のまま `Enter` で確定できます。英字の入力中は `Space` が半角スペースになります。

**`変換` キーは既定で AI 文章変換に割り当てられています。** 通常のかな漢字変換には `Space` を使います。[文章変換キーの変更方法](docs/guide-ja.md#26-文章変換と校正)

<details>
<summary>予測と変換で Enter・Tab・数字キーの動作が変わるとき</summary>

「予測・未選択」では`Enter`で入力中の文字を確定します。`Tab`で「予測・選択中」に切り替わり、`Enter`で選択候補を確定します。先頭候補が入力中の表示と同じなら、最初の`Tab`は別の表記があればその行へ進みます。通常の入力欄で予測一覧から`Space`で変換すると、一覧を開いたまま「変換中」に切り替わります。行のクリックで直接確定できます。変換直後の数字は文字入力です。候補移動またはMicrosoft IME方式の`Tab`で`1`～`9`の候補選択が有効になります。ATOK方式では変換中の`Tab`／`Shift`+`Tab`で次／前候補へ移動します。入力中の`無変換`は現在の文字列だけを変換し、確定後に入力モードを変更しません。完全なキー一覧と設定・辞書・診断の説明は [日本語ユーザーガイド](docs/guide-ja.md) を参照してください。

</details>

## 設定とプライバシー

タスクバーの入力モード表示を右クリックして［Sakura Input の設定］を選びます。インストール先の `sakura_settings.exe` からも開けます。

| 目的 | 設定とデータの扱い |
| --- | --- |
| キー操作を変える | [基本設定](docs/guide-ja.md#3-設定画面)で Microsoft IME 方式と ATOK 方式を選べます。端末などではアプリ別に予測を受け入れるキーを無効にできます。 |
| 辞書を移す | [ユーザー辞書](docs/guide-ja.md#4-コマンドライン設定)は MS-IME・ATOK・Mozc 形式で入出力できます。置換する前に既存の辞書を書き出してください。 |
| AI で文章を変換・校正する | [AI 文章変換・校正](docs/guide-ja.md#26-文章変換と校正)を実行したときだけ、入力中または選択中の文字列を設定した送信先へ渡します。 |
| 入力履歴を調べる | [開発者モード](docs/guide-ja.md#開発者モード)は既定で無効です。有効にするとキー操作や確定した文字列をこの PC に暗号化して保存します。 |
| 不具合を調べる | [診断ログとクラッシュダンプ](docs/guide-ja.md#7-診断と復旧)は自動送信されません。ダンプにはメモリ上の機密情報が含まれる場合があります。 |

## Sakura Pad（ローカルメモ）

設定画面の［Sakura Pad］から開くメモ帳です。変更は PC 内に自動保存され、メモの内容は IME の入力履歴、学習、ユーザー辞書、AI 文章変換には渡りません。GitHub 同期は未対応です。

[ショートカット](docs/guide-ja.md#sakura-pad)を有効にすると、同じ側の `Ctrl` を 2 回押して開けます。

<details>
<summary>Pad 全体の保護、旧形式のメモの移行、コピー時の注意点</summary>

Pad 専用の保護を設定していないメモは `%LOCALAPPDATA%\SakuraInput\pad\memo.bin` に、現在の Windows ユーザー向け DPAPI で暗号化して保存します。パスワードやセキュリティキー、確認コード（TOTP）の新規設定は **Sakura Pad 全体** が対象です。一覧の［その他］→［Pad 全体の保護設定］で保護方法を選び、登録時に表示される復旧キーを Pad の外に保存してください。

以前のバージョンで個別に保護したメモは、自動的に解除されません。Pad 全体の保護を設定した後、対象のメモの鍵ボタンから従来の方法で解除し、もう一度鍵ボタンを押して［はい］を選ぶと、全体保護に移行できます。移行後は Pad を開ける人がそのメモも読めます。［いいえ］で個別保護を残したまま再ロックします。

オプションの TOTP は同じ Windows ユーザー内で行う追加確認であり、独立した暗号化やオンラインサービスによる二要素認証ではありません。TOTP の状態保存が途中で中断された場合は、次回の読み出し時に、書き終わっていた保存を適用し、書きかけの保存を破棄します。Windows の時計が30秒ステップ3つ分以上だけ過去へ戻った場合（例えば、誤って進んでいた時計が修正された場合）は、記録された時刻を現在時刻へリセットするため、直前の失敗による待機（最大約60秒）のあとで正しいコードが再び受け付けられます。30秒ステップ1〜2つ分の巻き戻しでは、その試行は失敗として数えられ、時計が追いつくまで（最大約60秒）拒否されます。同じ Windows ユーザーの権限で Pad のデータを変更・巻き戻せる場合は、TOTP 確認を回避できることがあります。

全体保護を設定した Pad または解除中の旧形式の保護メモでコピーボタンを使うと、Windows のクリップボード履歴（Win+V）とクラウドクリップボードが内容を保持・同期しないようマークを付けてコピーし、Pad は 15 秒後に、そのコピーがまだクリップボード上にある場合にだけ消去します。保護を設定していないメモのコピーは従来どおりです。マークを設定できない場合は何もコピーされず、コピーできませんと表示します。クリップボードを監視する他のアプリはこのマークを無視することがあり、すでに貼り付けられた内容を取り戻すことはできません。

最大 200 件、タイトル 256 UTF-16 単位、本文 65,536 UTF-16 単位です。保存は一時ファイルへ書き出してから公開し、検証済みバックアップを1世代保持します。読めない既存データは上書きせず、偽の「保存済み」を表示しません。

</details>

## 更新とアンインストール

- **更新**　設定画面を開くと、既定で GitHub Releases に更新を確認します。起動時の確認だけでインストールは始まりません。［今すぐ確認］で更新が見つかったら、［はい］でインストールします。[更新の設定と旧版からの移行](docs/guide-ja.md#6-更新)
- **削除**　Windows の［インストールされているアプリ］から削除します。設定、ユーザー辞書、学習データ、診断情報は既定で残ります。[ユーザーデータも削除する場合の注意点](docs/guide-ja.md#8-アンインストール)

## 開発者向け

Windows で PowerShell 7、MSVC ビルドツール、Windows SDK、rustup を用意します。Rust のバージョンと対象アーキテクチャは [rust-toolchain.toml](rust-toolchain.toml) に固定しています。リポジトリのルートで変換コアの単体テストを実行できます。

```powershell
./ci/run-test-quiet.ps1 -Name 'core tests' -Command { cargo test --locked -p sakura-core --lib }
```

- [設計](DESIGN.md) · [構成と依存規則](docs/architecture/README.md) · [契約一覧](docs/contracts/README.md)
- [テストの実行方法](docs/decisions/test-output.md) · [CI の検査項目](.github/workflows/ci.yml) · [フェーズ別の合格基準](PLAN.md)
- [辞書の生成](data/README.md) · [インストーラーの作成](installer/README.md) · [更新署名の仕様](verification/update-signing-v2.md)

## ライセンス

本体と[候補の並べ替え](docs/guide-ja.md#27-長い読みの候補の並べ替え)に使うモデル `Sakura-Rerank-Tiny-v1` と `research.5` は [MIT License](LICENSE) です。全文候補を作る Mitsume v1 nano のモデルとエンジンには Apache License 2.0 が適用されます。辞書データと ONNX Runtime の出典・ライセンスは [第三者の著作物](THIRD_PARTY_NOTICES.md)、[Mozc 辞書](THIRD_PARTY_LICENSES/mozc-dictionary.txt)、[smile-chat 用語集](THIRD_PARTY_LICENSES/smile-chat-public-MIT.txt) を参照してください。
