## Issue #27 Sakura候補ポップアップ（自動検証・通常light実画面確認済み）

### 予測から変換への移行

- engine の `Session` が選択状態を持つ。予測の `Compact` は未選択、`Expanded` は選択中を示し、どちらも1ページ表示する。先頭行のままでも選択開始時に表示を更新する。未選択時は番号を薄く表示し、選択色と用語説明を出さず、UI Automation でも未選択と伝える。行のクリックは引き続き可能。
- 分類済みの通常入力欄で、同じセッション・世代の予測が表示中なら変換時もページを開く。変換の表示行数と数字キーの有効化は独立している。#526 では、展開したまま数字入力を受け付ける変換をレンダラーに `UnfocusedPage` で通知する。既存 TSF のキー応答は `Expanded` を維持する。候補移動・展開操作前は数字を文字として扱う。
- `matching_predictions` と `PredictionOrder` は単一文節の直接変換で、読みと表記が一致する既存候補を後続ページから最大3件移す。先頭3行、初期選択、既に先頭ページにある一致候補の位置を守り、その後ろに空きがある場合だけ移す。表示、クリック、番号、確定は同じ対応表を使う。文節変更・取消・確定時に破棄する。確認先は `candidate_behavior_tests.rs` と `candidate_projection.rs`。
- renderer は表示中の幅と配置判断用の高さを維持する。表示行とクリック範囲は現在の有効な候補だけに限定し、非表示や入力欄の切り替えで過去の候補を表示し続けない。確認先は `candidate_tests.rs` と `candidate_detail_uia.rs`。

### 初期設計と検証記録

- 候補表示はrenderer所有のWin32ポップアップであり、non-activating、click-through、キャレット追従、DPI対応、UI Automation公開を維持する。engine／TSFが持つ候補順、選択、ページ、候補種別の意味をrendererが変更してはいけない。
- Sakura独自の見た目は、low-contrastの暖色系neutral、Yu Gothic UI、28 logical px行、候補番号／文字列／注記の列、260–480 logical pxのcontent-aware幅、控えめな種別・ページfooter、passiveなページ位置rail、選択行のmuted sakura 2 logical px railである。候補文字列を主階層とし、注記・ページ情報は補助階層にする。
- light／dark paletteに加え、Windows high-contrastではsystem roleを使う。UI-less hostには`ITfUIElement`候補データ経路を保ち、popupの可視性に依存させない。compact／expanded表示は既存のengine semanticsとキー操作を維持し、新しい候補定義や操作を追加しない。
- 実装は通常のWin32 popupをGDI（`CreateFontW`／`DrawTextW`／brush）で描く。layered windowやDirectWriteを使う設計として説明しない。これはrendererの描画境界だけの変更で、候補用raster assetの再生成は不要であり、Issue #26のmode-indicator assetを変更・流用しない。
- unit testと実renderer processのintegration testにより、compact／expanded semantics、260–480 logical px幅、DPI変更、non-activation、キャレット追従、ページ、数字選択、UI Automation公開は自動検証済み。最新版再インストール後の通常light実画面スクリーンショットでは、候補本文、右側annotation列、淡い選択面と桜色rail、予測footer、`1–9/9`ページ表示を目視確認済み。Issue #27の検証記録ではmode-indicator assetに差分がないことも確認済み。残る受け入れ作業はdark／Windows high-contrastの実画面確認だけである。
