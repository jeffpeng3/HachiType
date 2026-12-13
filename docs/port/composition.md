# 組字模型、游標與片段編輯

`crates/ht-core/src/composition.rs` 的 `Composition` 是組字的權威來源：文字、游標、
片段與所有權都在同一份模型，語言只決定讀音與轉換後端。

## 資料模型

| 型別／介面 | 內容 |
|---|---|
| `CompSegment { span, reading, units, lang, owner }` | `span` 是輸出字串的 rune 半開區間 |
| `Owner::Auto` | 輸入或系統轉換結果；每次轉換都可以改寫 |
| `Owner::User` | 使用者選字、`j`／`k`、F6–F10、拆回讀音、滑鼠鎖定；原樣保留 |
| `Session::composition()` | 目前組字模型 |
| `Session::auto_runs()` | 會被送去轉換的連續 `Auto` 區段 |
| `Session::convert_auto_runs()` | 逐段呼叫注音／日文後端 |
| `Snapshot.owners` | 與 `segments` 對齊的所有權，供外殼標示 |

## 最小單位：一次輸入 token

刪除、游標換算與候選 target 都以 `DisplayUnit` 為索引。一個 unit 是一次輸入
token，可以佔 1 到多個顯示字元：

| 型別／欄位 | 內容 |
|---|---|
| `DisplayUnit.surface` | 顯示字面，1..n 個字元 |
| `DisplayUnit.keys` | 產生這個 unit 的原始按鍵，唯一真相 |
| `DisplayUnit.reading` | 衍生讀音；沒有讀音時是 `None` |
| `DisplayUnit.lang`、`owner`、`meta` | 語言、所有權與來源種類（注音、注音符號、かな、漢字、字面） |

- `きょ`、`っか`、`今日` 各是一個 unit；`わ`・`た` 與 `ワ`・`タ` 是兩個。
- 注音未完成的每個符號各自是一個 unit；打了聲調或選字後才合成詞典單位。
- `units()` 的 `surface` 串接起來必須等於 `preedit`。
- 對外游標仍是 rune 邊界（TSF 需要 `cursor_rune`／`cursor_utf16`），但內部先
  用 `unit_index_at_rune()` 換成 unit index；不能拿 rune 直接當 unit index，
  否則 `きょ` 會被拆成兩個單位。

`User` 以同語言讀音單位保存，不是顯示字串位移。轉換後由
`Composition::replace_segments()` 依讀音套回：讀音相同保留 `User`（顯示可更新）；
讀音改變（片段內刪字、改音）退回 `Auto`；在片段前插入則平移標記。

`auto_runs()` 把相鄰、同語言、有讀音單位的 `Auto` 片段連成一段；`User`、字面
文字與語言切換會切開。每段帶 `ConvertContext { left, right }`，只轉換 `Auto`
區段，前後文脈供後端使用。

注音的 `Session::locks` 是推導結果：`sync_zh_locks` 把 `User` 標記換成
`decode::Lock`。日文 `ja::live::Controller` 的 `user_segments` 也是快取，所有權
由 `Composition` 推送。

## 游標

- 對外游標是 rune 邊界；`Snapshot.cursor_rune` 與 `cursor_utf16` 描述同一個位置。
- 內部決策先換成 unit index：候選作用在游標所在的 unit，刪除也以 unit 為範圍。
- 游標在片段結尾屬於下一個片段；在整段結尾算最後一段。
- 暫存注音非空時不移動游標；完成的音節插在游標位置，游標移到該音節後。
- 游標移到中間後，候選只算游標所在 unit；選字只鎖定該段，其他片段由整段解碼
  重算。游標回到結尾恢復整段候選。
- 對外游標一律用 rune；內部不得用位元組位移切 `base`。

## 按鍵

| 按鍵 | 行為 |
|---|---|
| ←／→ | 候選窗關閉時移動游標；已在頭尾時換候選。候選窗開著時屬候選介面 |
| Home／End | 不屬於輸入法：一律交還應用程式，不移動游標，也不選候選 |
| Backspace | 先關候選窗，再刪游標左邊一個 unit |
| Delete | 先關候選窗，再刪游標右邊一個 unit；游標在結尾時不動作 |
| Shift＋←／→ | 縮短／加長游標片段的讀音長度，重新解碼候選 |
| ↓／↑ | 進入選取模式與換候選；第一下只進入選取模式 |
| `j`／`k` | 選取模式中換候選，只套用到游標片段 |
| Enter | 游標片段編輯中先把候選套到該段；其餘情況送出整段組字。未完成的注音以字面送出（例 `重ㄧ`），不補一聲、不補聲調 |
| Esc | 先關候選窗並離開片段編輯，保留組字；再按才清暫存或整段 |

Backspace／Delete 一次刪一個 `DisplayUnit`：`きょ` 整個消失，`っか` 一次帶走
促音加後面的假名，`今日` 選字後也是一個 unit。未完成的注音符號與羅馬字本身就是
unit，所以一次只刪一個符號。

`keep_candidates` 在片段換字成功後保留候選窗與選取模式，Esc 或游標離開片段才恢復
一般顯示。

## 注音游標與選字保留

未完成的注音不再因為游標移動而凍結成原始按鍵。游標可以停在注音符號之間，
`pending_cursor` 記住區塊內位移；新符號依正規順序插在游標位置，Backspace 刪
游標左邊的 unit。離開注音 lane 時才清掉這個位移。

刪除一個 unit 後，待套用快照（`UnitOverride::Pending`）在按鍵流未變時保留
其餘 unit 的字面與 keys，重建不會把已顯示的 `召` 重新解碼成 `照`。`Composition` rematch 也會先依 `User`
標記切開片段，所以 `徵召` 選了第一個 unit 後，第二個 unit 再選 `兆` 仍會保留；
數字鍵套用同一條路徑。

`-` 是 ㄦ 的注音鍵，不再當標點字面：`-6` 完成後顯示並送出「而」，`-3` 是
「爾」、`-4` 是「二」、單獨 `-` 加空白是「兒」。其他標點鍵維持原本語意。

## 空白在注音 lane 的兩種身分

注音組字中的空白只有兩種身分，沒有「送出」或「選字」：

| 狀態 | 空白鍵 | 文件寫法 |
|---|---|---|
| 有音節在等待聲調（`ZhInput::awaiting_tone()`） | 一聲鍵 `ˉ` | `_` |
| 沒有等待聲調的音節 | 字面空白 | `<space>` |

- 「等待聲調」是顯式狀態：`ZhInput` 的 composer 保持非空。單獨的 ㄓ、ㄕ、ㄙ、
  ㄧ、ㄨ 等字母串就算剛好是合法音節，也不是完整音節；要等到聲調鍵（`_`）才
  完成，不能靠「字串剛好合法」自動完成。
- 連續輸入下一個注音鍵時，前一段沒打聲調鍵的音節**不**隱式補一聲：同類別符號
  在composer內取代前一顆，整段維持等待聲調。要送出連續音節，每顆都要聲調鍵
  （空白＝一聲）。聲調嚴格：沒有「無聲調輸入可接受」的設定，缺聲調的音節一律
  不完成、不選字。
- 沒有等待聲調時，空白是字面字元，留在注音組字區（短的注音組字在下一個字元
  才交回混打）；不會選字、不會送出、也不會觸發 settle。
- `ZhInput::press_space()` 在 composer 為空時回 `Ignored`，由 `Session` 插字面
  空白；注音前端沒有 commit 路徑。
- 例：`xl3g_jp42l4go65_2l428604`（`_`＝空白）打完是 9 個音節、仍在注音 lane，
  對應「老師問道誰知道答案」。

## Mixed 模式

Mixed 的邊界由 `crate::mixed::plan_input()` 對整段按鍵流切分，再由
`Session::apply_latin_split()` 寫進 `base`、`segments` 與 `Composition`。英文詞、
英文前綴、注音音節、日文羅馬字與數字／標點的邊界都由同一條 tokenize／DP／後處理
決定，UI 不自行猜。

- 顯示字串上的游標是 `mixed_cursor`（rune 位移）；`MIXED_CURSOR_END` 代表結尾。
- 未完成的注音不轉字：沒有聲調鍵也還沒按空白時顯示原始注音。打了聲調、按空白
  （一聲）或明確選字才轉換。
- 注音 lane 已有完成音節時，接得上的注音前綴優先於英文原型詞：`ㄕㄟ` 的按鍵
  `go` 不會在長句中途把整段交回混打；組字開頭仍照原規則讓 `go` 走日文推斷／
  混打。
- 刪除以 unit 為範圍：先由 rune 游標換成 unit index，再把整個 unit 在按鍵流的
  範圍移除後 `replay()`；游標留在原位。候選窗開著時先關窗。
- 候選 target 是游標所在的 unit（caret 模型），不是單一 rune。只有 ↓／↑ 開窗；
  `PageUp`／`PageDown` 交給宿主；空白只插空格。游標在結尾按 ↓ 時先左移一格，
  候選最後那個 unit。
- 選了原始按鍵、注音字面或かな分解後，游標停在該字面尾端，字面維持可拆回的單位；
  再開候選仍還原完整清單。
- 日文推斷（`ja_run`）遇到羅馬字接不上的按鍵時，已顯示的日文變成固定字面，未完成
  的羅馬字放回 `AsciiInput`，觸發鍵交回混打；不會停在半截 `w`。
- 長英文 run 超過詞表查詢窗口（48 字元）後仍照字面續接，不會從中間被重判成注音
  或かな。

## 程式位置

| 檔案 | 內容 |
|---|---|
| `crates/ht-core/src/composition.rs` | `Composition`、`CompSegment`、`Owner`、`AutoRun`、`ConvertBackend` |
| `crates/ht-core/src/session/composition.rs` | Session 與模型的橋接與寫回 |
| `crates/ht-core/src/session/backends.rs` | 注音／日文後端與 `convert_auto_runs` |
| `crates/ht-core/src/session/core.rs` | 游標、片段、候選套用 |
| `crates/ht-core/src/session/mixed.rs` | Mixed 的刪除、游標與候選 |
| `crates/ht-core/src/mixed.rs`、`mixed_latin.rs` | 切分與拉丁字串 |
