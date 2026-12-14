# 設定：檔案、引擎與設定程式

`settings.json` 是使用者設定的唯一來源。`ht-settings` 定義資料模型、驗證與原子
寫檔；`ht-engine` 啟動時讀取並套用到 `SessionConfig`；`ht-settings-ui` 是編輯
介面。三者不各自維護一份 JSON 契約。

## 檔案位置與優先序

- `--settings <path>` 有給就讀它；否則用 `ht_settings::paths::settings_path(資料根目錄)`。
- Linux 的標準資料目錄是 `$XDG_DATA_HOME/hachitype`（未設時
  `~/.local/share/hachitype`），`settings.json` 直接放在資料根目錄；不讀也不搬
  舊的 `0c`／`zuin` 目錄。
- 沒有資料根目錄（`--allow-empty-data` 且沒給 `--settings`）時不讀檔，使用平台
  預設值。
- 優先序：CLI（`--neural`）→ `settings.json` 的 `ja_neural_mode` →
  舊欄位 `selection` 的遷移結果 → 平台預設。
- `--mode` 已移除；語言由 `primary-language` 決定，引擎一律混打。
- `--print-settings` 印出引擎真的會讀的生效值與 `settings_state`
  （`ok`／`missing`／`corrupt`／`unreadable`），不載入資料。只給外殼用的
  欄位（`esc_clear`、`space_selects`、`advance_after_select`、`left_shift` 等）
  與舊的 `selection` 摘要不再出現在輸出。

缺檔不警告；壞檔、讀不到或單一欄位不合法只記警告，引擎照常啟動。未知欄位保存在
`Settings::extra`，存檔時原樣寫回；已退休的欄位直接丟棄，不警示也不寫回；schema
比程式新時只讀。

## 熱重載

`crates/ht-engine/src/config_watch.rs` 每秒 `stat` 設定檔（mtime + size）。變更時
重讀並走與啟動相同的驗證，成功才更新：

1. `Registry` 的 keymap、bindings、effective 設定與 `settings_revision`。
2. 各 worker 在下一次請求開頭 `sync_settings()`，用 `Session::apply_config` 套到
   自己的 session；只換設定與衍生狀態，不清組字。
3. `settings_revision` +1；讀檔失敗、JSON 壞掉或 chord 不合法時保留舊設定，
   錯誤放進 `HealthInfo.settings_error`。
4. `Request::ApplySettings` 立即走同一條路徑並回傳新的 `HealthInfo`。

TSF 在 `Ready` 取得 bindings，取得焦點時刷新，按鍵路徑最多每 5 秒用 `Health`
輪詢。只有 `settings_revision` 變了才換表。

## 欄位與行為

設定表面分三層：**UI 可見**（有 runtime 讀者，使用者在設定程式看得到）、
**隱藏**（保留給舊檔相容、外殼投影或已棄用，不進 UI）、**已退休**（讀檔丟棄、
不警告、不寫回、不能 `set`）。新增 key 時必須同時決定 UI 位置；若選擇隱藏，
要在下表寫明理由，不能只留一個沒有出口的 spec。

### UI 可見

| 欄位 | 影響 | 設定程式位置 |
|---|---|---|
| `document-context` | 個人學習是否使用文件上下文 | 注音／學習 |
| `punctuation` | 送出前補全形逗號 | 注音／注音規則 |
| `ctrl-punctuation` | Ctrl＋標點打全形 | 注音／注音規則 |
| `zhuyin-error-hint` | 打錯注音時提示 | 注音／注音規則 |
| `cjk-latin-space` | 漢字與英文字母相連處補半形空格 | 注音／注音規則 |
| `shift-symbol-halfwidth` | Shift＋符號打半形（`all` 仍只從 CLI 設定） | 注音／注音規則 |
| `selection-keys` | 候選選字鍵 | 注音／注音規則 |
| `output-variant` | 繁體／簡體輸出；需 `opencc/`。`shinjitai` 尚未接輸出層，UI 不提供 | 注音／輸出 |
| `ja-neural-mode` | `auto`、`quality`、`off` | 日文／轉換 |
| `ja-conversion` | `live`（逐字）／`sentence`（整句） | 日文／轉換 |
| `ja-learning` | 日文個人學習 | 日文／候選與詞庫 |
| `primary-language` | 主要語言：`zh`（混打）或 `ja`（日文 lane） | 輸入／語言 |
| `toggle-key` | 中英切換鍵；引擎轉成外殼的 left／right shift 能力 | 輸入／鍵位與模式 |
| `start-mode` | 啟動時注音或英文；沒有 Shift 可切回注音時固定注音 | 輸入／鍵位與模式 |
| `emoji-shortcut` | `=` 開 Emoji 選單或關閉 | 輸入／鍵位與模式 |
| `keybind-symbol-menu` | 符號選單 chord | 輸入／快捷鍵 |
| `keybind-emoji-palette` | 表情選單 chord | 輸入／快捷鍵 |
| `style-shift-space` | Shift＋空白的行為 | 習慣／Shift 組合 |
| `style-shift-letter` | Shift＋字母的行為 | 習慣／Shift 組合 |
| `style-punctuation` | Ctrl＋標點的對照表 | 習慣／標點 |

### 隱藏（保留但不在 UI）

| 欄位 | 理由 |
|---|---|
| `selection` | `ja-neural-mode` 的舊 alias；舊檔遷移用 |
| `ja-live-conversion` | `ja-conversion` 的舊 alias；舊檔遷移用 |
| `left-shift` | `toggle-key` 的舊 alias；舊檔遷移用 |
| `language` | `primary-language` 的舊 alias；舊檔遷移用 |
| `output-simplified` | `output-variant` 的舊 alias；舊檔遷移用 |
| `esc-clear` | 外殼行為；引擎不投影、也不放進 `--print-settings` |
| `simplified-hotkey` | 外殼行為；引擎不投影、也不放進 `--print-settings` |
| `preview-0-2` | hidden spec 的相容 no-op：只接受 `on`、`keys()` 不列、不寫回 |

### 已退休（26）

`RETIRED_KEYS`（`crates/ht-settings/src/settings.rs`）共 26 個 top-level 鍵：
`preview_0_2`、`language_memory`、`language_hotkey`、`english_profile`、
`mixed_input`、`caps_lock_english`、`fuzzy`、`candidate_parallel`、
`keyboard_layout`、`candidate_enter`、`mode_memory`、`ja_input_method`、
`english_autocomplete`、`space_selects`、`advance_after_select`、
`candidate_cursor`、`candidate_layout`、`emoji_equals_first`、`ja_ambiguous`、
`ja_symbols`、`ja_model`、`model_mode`、`model_residency_mb`、
`allow_placeholders`、`ja_rerank`、`toneless`。

另外 `input_profile.values` 的退休鍵（`style-tab`、`style-up`、
`style-candidate-tab`、`style-candidate-space`、`style-page-size`、
`style-shift-delete`、`style-candidate-navigation` 等）與 `Rules` 退休欄位
（`candidate_navigation`、`shift_delete`、`up`、`candidate_tab`、
`candidate_page_size`、`tab`、`candidate_space`）在讀取時清掉或補回預設；
舊規則值 `0c`（含未退休的 `punctuation`）映射到 `hachitype`，不鎖唯讀。

舊 `settings.json` 或舊 `input_profile` 帶這些鍵時：可載入、不唯讀、不警告，
存檔不寫回；`values` 與 `rules` 兩層都清。`Rules` 的退休欄位在讀取時補回 HachiType
預設，避免舊 `Rules::validate` 因缺欄位失敗。

`max_candidates` 不是設定欄位；固定 `DEFAULT_MAX_CANDIDATES = 200`。

## 設定程式

`ht-settings-ui` 是 GPUI 原生視窗，讀寫全部經過 `ht-settings`。分頁與項目：

- 注音：學習、注音規則（標點、聲調、錯誤提示、中英空格、符號寬度、選字鍵）、
  輸出字形。
- 日文：神經轉換模式、変換方式、個人詞庫開關。
- 輸入：符號／表情快捷鍵、主要語言、中英切換鍵、啟動模式、Emoji 選單。
- 習慣：Shift＋空白、Shift＋字母、標點風格。
- 資料：資料根目錄、設定檔、manifest 與模型狀態（唯讀，可重新檢查）。

每個開關與下拉都有說明文字與預設值標記；頁面有「重設全部」按鈕，快捷鍵欄位另有
逐項「重設為預設」。快捷鍵欄位即時驗證 chord，存檔後由引擎熱重載接手。已退休的
設定項不再顯示，JSON 欄位也不再寫回；alias 只保留給舊檔遷移。資料頁依 `ht-data`
的 catalog 列全部 7 個角色與候選路徑；缺檔顯示「缺少（0/n）」。

第一次啟動就建立 `settings.json`，之後每次變更立即存檔。寫入走
`ht_settings::atomic_file`：在目的目錄建唯一暫存檔（檔名含 pid、奈秒時間與序號，
以 `create_new` 避免碰撞）、寫入後 `sync_all`、`rename` 覆蓋目標，Unix 再
fsync 父目錄；Windows 沒有目錄 fsync，改由檔案系統保證改名可見。任一步失敗
會刪掉暫存檔，原檔保持不動。壞檔或較新 schema 不覆寫，`recover()` 會隔離
0 byte 或損毀的檔再重建。`settings.json` 的單一 writer 是設定 UI；
`ht-settings` 沒有跨行程鎖契約。
