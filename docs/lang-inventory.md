# 語言特定行為清單（lang-inventory）

last-updated：2026-12-03；來源基線：`e486183`（0.1.43，`main`）；文件修訂：`8c5feea`（初版）、`6389e51`（進度表修訂）。

> **歷史註（2026-12-16 補記）**：`ht-tsf` 已完成 cutover（`tsf-adapter-cutover`），
> 本文件對 `crates/ht-tsf/src/route.rs`（T14、第 9 節）與 `crates/ht-tsf/src/service.rs`
> 本地決策的引用是 `e486183` 基線的清點紀錄，**該檔已刪**；決策現在在
> `crates/ht-engine/src/host/route.rs`／`host/session.rs`（`english_route` 等語意
> 照搬）。本文件其他列的行號也可能因後續重構漂移，修語言行為時以現行程式碼為準。
> 這是一份歷史盤點，不是目前的現況表。

本檔是重構進度表，不是一次性稽核報告。每一列都要能對回原始碼；每次改語言行為時，同一個 commit 要更新狀態、階段、證據與 blocked-by。

## 0 背景與七個系統性問題

核心只剩混打：`ht_core::Mode` 只有 `Mixed`，真正決定行為的是四組狀態——`zh_lane`（這次組字是否走注音狀態機）、`ja_run || ja_only`（是否走日文羅馬字）、`segments[].mode`（顯示片段語言）、`units[].lang`（顯示 unit 語言）。外殼 `ht-tsf` 另外保存 `english`，它是中英模式，不是核心語言。

七個系統性問題（本文件不再依賴 `/tmp` 的稽核報告）：

1. **`Mode` 不是語言權威**：`Session::mode()`／`Engine::mode()` 永遠回 `Mixed`，但 API、設定與 health 仍讓它看起來像答案。
2. **外殼英文不送 IPC**：`ht-tsf` 自己翻 `english`，核心不知道；同一鍵在外殼與核心可能有不同語言。
3. **`mode_memory` 是死設定**：settings 可寫、TSF 可讀，engine 的 `HealthInfo::as_info()` 不送，實際永遠 false。
4. **`Ready` 沒有 `info`**：`ensure_open()` 從 `reply["info"]` 讀 `start_mode`、`mode_memory` 與能力，重連後全部清成 false。
5. **`sync_epoch()` 用啟動 factory**：重建 session 沒重套 `settings_effective`，`ja_only`、`primary_language`、`rules` 回到啟動值。
6. **日文有三套推斷**：`try_japanese_run()`、`mixed_latin::split()` 的 DP、`RomajiInput` 狀態機；畫面片段與按鍵 lane 可以不同步。
7. **兩套 `Lang`**：`ht_core::Lang` 是 `Zh/Ja/En/Mixed`，`composition::Lang` 是 `Zh/Ja/Literal`；轉換散落在多個手寫 `match`。

名詞：`segments[].mode` 是顯示片段語言；`units[].lang` 是顯示 unit 語言；`composition.lang` 是組字模型語言；`ja_run` 是混打自動推斷的日文；`ja_only` 是設定強制日文入口；`english` 只存在外殼。

### 0.1 階段順序與相依

- `A1` 先做，沒有相依；先移除死設定與死 API，後面才不會邊改邊保留假契約。
- `A3` 接著做（依賴 A1 清掉多餘變體）；先有單一 `Lang` 轉換，A2 才能安全建 `current_lang()`。
- `A2` 依賴 A3；完成後 B、C、D 才能共用同一個語言答案。
- `B` 依賴 A2（重建要還原語言）；`C` 與 `D` 可在 A2 後並行；`E` 最後做，需 C/D 的穩定路由與外殼同步當測試基礎。
- `保留` 全程不動，但每一項都要有理由與明確的待補測試名稱或方向；沒有測試方向才退回 `待處理`。

## 1 摘要

- 稽核 86 項：待處理 83、已消滅 0、保留 3。
- 本次逐檔補 31 項（N1–N32，N6 已併入 C10，實際新增列 31）：待處理 26、保留 5。
- 合計 117 項。分組：死設定 9、死 API 4、重複判斷 52、歷史旗標 16、重連重置 7、推導不一致 29。
- 基線沒有任何項目是「已消滅」；`保留` 只給明確應留下的語言特定行為。
- 計數說明：合併 N6 後總數 117、新增列 31、階段 C 21；C5／N16／N17 與 T9 由 `保留` 改為 A3 `待處理`（待處理 +4），E6 移到推導不一致、E7 移到重連重置，所以待處理 109、保留 8、死設定 9、重連重置 7、推導不一致 29；新增待處理 26。

## 2 狀態、階段與更新規則

### 2.1 狀態

- `待處理`：尚未開始；現況仍有此判斷。
- `進行中`：已有 code commit 或 PR，但還沒有可驗證的完成證據；備註要寫 owner 或 PR。
- `部分完成`：複合項目只完成一部分；備註必須列出「已完成／未完成」的子行為。
- `已消滅`：重構後已移除且沒有替代路徑；證據欄要有測試名稱、grep 結果或 commit。
- `保留`：語言特定且刻意留下；備註要有理由，證據欄要有測試或明確的待補測試。

### 2.2 階段

- 階段：`A1` 死設定／死 API、`A2` 單一語言推導、`A3` Lang 型別統一、`B` 重連／重建、`C` 路由／lane、`D` 外殼模式同步、`E` 歷史旗標／啟發式、`保留` 不處置。
- `A1`：死設定與死 API 移除：刪掉沒有讀者的設定、永遠回 Mixed 的 API、重複預設。
- `A2`：單一語言推導：建立 current_lang()，統一 lane、segment、unit、候選與學習的語言來源。
- `A3`：Lang 型別統一：ht_core::Lang 與 composition::Lang 用一組轉換，禁止手寫 match。
- `B`：重連與重建：Ready 帶同一份 health、sync_epoch 重套 settings_effective、新 session 依政策還原語言。
- `C`：按鍵路由與 lane 收斂：router、legacy、lane 進出、重播與刪除只留一條決策。
- `D`：外殼模式同步：ht-tsf 的 english 與 core 的語言狀態用一個事件同步，不靠覆蓋。
- `E`：歷史旗標與啟發式清理：grace、long-run 長度、小寫、英文詞前綴集中成可測試規則。
- `保留`：明確的語言特定行為，保留但必須有理由與明確的待補測試名稱或方向。

例子：`S3` 的 `has_start_mode` 等旗標只在讀檔遷移時用一次，之後沒有 runtime 讀者，所以是 `A1`；`S4`／`S5` 的舊 `mode`／`language` 仍會改變啟動語言，是活的歷史語意，所以是 `E`。`E7` 的 factory 凍結是重建路徑問題，和 `E10` 同一病因，所以放 `B`，不是 `A1`；`E6` 的 `start_mode` 熱重載失效屬外殼開機模式，放 `D`。

### 2.3 每階段完成條件

- `A1`：所有 A1 列為 `已消滅` 或 `保留`；`mode_memory` 只剩 settings-ui／文件；runtime 不再有 `Mode` 分支；舊設定遷移有測試。
- `A3`：只剩一組 `Lang` 轉換；`Lang::Zh =>` 只出現在轉換 module；`composition::Lang` 與 `ht_core::Lang` 的來回轉換有 property test。
- `A2`：`current_lang()` 有單元測試；所有 A2 列不再 `待處理`；同一串按鍵的 `segments[].mode`、`units[].lang`、`in_ja_lane()` 一致。
- `B`：`Ready` 與 health 能力一致；`ensure_open()` 重連不掉 F6–F10／Convert／簡體；`sync_epoch()` 重套最新設定有整合測試。
- `C`：router、legacy、lane 進出、重播、刪除只剩一條決策；每個 lane 的邊界 corpus 有測試。
- `D`：`english` 與 core 語言狀態有同步事件（或協議明文寫死 raw）；toggle 不覆蓋核心片段語言。
- `E`：grace、長 run、小寫、英文詞前綴集中成可測試規則；tie-break 與長度門檻有 corpus 測試，grep 不再命中重複門檻。
- `保留`：每列都有理由與明確的待補測試名稱或方向；沒有測試方向才退回 `待處理`。

### 2.4 更新規則

- 誰改：每個階段 PR 的作者負責改表；reviewer 在 review 時確認「行為變更 → 表格有對應變更」。
- 什麼時候改：同一個 commit 內改；不要等階段結束才補。行為已合併但表沒改，視為該 PR 未完成。
- 狀態轉移：`待處理`→`進行中` 需有 code commit／PR；`進行中`→`部分完成` 需列出已完成子行為；`部分完成`→`已消滅` 需測試、grep 或 commit 證據；`保留` 只能由有理由與明確待補測試的項目使用。
- 證據欄：填測試名稱、grep 指令與結果、或 commit hash。沒有測試時填 `—（原因）`，不可空白。
- 每次更新 `last-updated`；若引用行號的檔案被別的分支改動（例如 `tab-suggest` `7c7b596` 會動 settings/core/session），先重跑第 10 節的行號檢查再更新。

## 3 進度表（86 項）

| ID | 檔案:行 | 判斷式 | 狀態 | 階段 | 備註 | blocked-by | 證據 |
|---|---|---|---|---|---|---|---|
| S1 | `crates/ht-settings/src/settings.rs:495-500` | goos == darwin 時 mode_memory = shared，否則 native | 待處理 | A1 | 全系統無實際讀者；和 ht-tsf 的 shared 判斷形成假契約；待 Q1 | Q1 | `e486183` 靜態清點（未修） |
| S2 | `crates/ht-settings/src/settings.rs:514-551` | start_mode 預設注音、primary_language 預設 zh、ja_input_method 預設 romaji | 待處理 | A2 | 任何沒有保存中英模式的新 session 都回注音 | — | `e486183` 靜態清點（未修） |
| S3 | `crates/ht-settings/src/settings.rs:577-585` | has_start_mode、has_primary_language、has_output_variant 決定舊欄位誰優先 | 待處理 | A1 | 只記有沒有寫，不分辨空字串或非法值 | — | `e486183` 靜態清點（未修） |
| S4 | `crates/ht-settings/src/settings.rs:642-659` | 舊 mode=en 轉 start_mode=english；zh 與 ja 只寫 legacy_mode | 待處理 | E | mode=ja 不再影響啟動語言 | — | `e486183` 靜態清點（未修） |
| S5 | `crates/ht-settings/src/settings.rs:663-674` | 沒有 primary_language 時把舊 language=zh/ja 投影成 primary_language | 待處理 | E | 和 mode=ja 是兩條不同的舊欄位遷移 | — | `e486183` 靜態清點（未修） |
| S6 | `crates/ht-settings/src/settings.rs:726-728` | primary_language == ja 才回 japanese() | 待處理 | A2 | ko 等未知值全部變中文；待 Q3 | Q3 | `e486183` 靜態清點（未修） |
| S7 | `crates/ht-settings/src/settings.rs:795-802` | effective_primary_language 只輸出 ja 或 zh | 待處理 | A2 | 讀入保留原值、輸出又改寫，前後不一致；待 Q3 | Q3 | `e486183` 靜態清點（未修） |
| S8 | `crates/ht-settings/src/settings.rs:804-821` | start_mode == english 且未被 start_mode_locked 鎖住；toggle_key=none 在非 Windows 鎖成注音 | 待處理 | D | darwin 的 start_mode=english 永遠被忽略；待 Q4 | Q4 | `e486183` 靜態清點（未修） |
| S9 | `crates/ht-settings/src/settings.rs:1081-1082, 1179-1180` | 寫回 mode_memory、start_mode、effective_primary_language | 待處理 | A1 | 寫回正規化值，原始未知值消失；待 Q1 | Q1 | `e486183` 靜態清點（未修） |
| S10 | `crates/ht-settings/src/settings.rs:1537-1542, 1645-1647, 1668-1670` | spec(start-mode)、spec(mode-memory)、spec(primary-language) | 待處理 | A1 | mode-memory 可設定但沒有 runtime 讀者；待 Q1 | Q1 | `e486183` 靜態清點（未修） |
| S11 | `crates/ht-settings/src/settings.rs:357-358` | legacy_mode: Option<String> 只保留舊 mode 原值 | 待處理 | A1 | 容易被誤認為還有語意 | — | `e486183` 靜態清點（未修） |
| I1 | `crates/ht-core/src/inputstyle.rs:133-180, 208-230` | Preset.behavior 另寫 start_mode=zhuyin、mode_memory=native、darwin=shared | 待處理 | A1 | 和 Settings::default_for_platform 各自維護，沒有共用常數 | — | `e486183` 靜態清點（未修） |
| E1 | `crates/ht-engine/src/config.rs:205-208` | overrides.mode.unwrap_or_else(mode_from_settings) | 待處理 | A1 | CLI 優先，但所有值最後都是 Mixed | — | `e486183` 靜態清點（未修） |
| E2 | `crates/ht-engine/src/config.rs:220` | ja_only: settings.japanese() | 待處理 | A2 | primary_language=ja 唯一真正影響引擎的入口；待 Q3/Q6 | Q3,Q6 | `e486183` 靜態清點（未修） |
| E3 | `crates/ht-engine/src/config.rs:239` | start_mode: settings.effective_start_mode(goos) | 待處理 | D | 只在 !mode_known 時被外殼採用；待 Q4 | Q4 | `e486183` 靜態清點（未修） |
| E4 | `crates/ht-engine/src/config.rs:264-266` | mode_from_settings(_settings) 永遠回 Mode::Mixed | 待處理 | A1 | 函式名稱說 from settings，實際忽略參數 | — | `e486183` 靜態清點（未修） |
| E5 | `crates/ht-engine/src/config.rs:272-275` | base.mode = effective.mode；base.ja_only = effective.ja_only | 待處理 | A2 | ja_only 熱重載會立刻改變 in_ja_lane()；待 Q6 | Q6 | `e486183` 靜態清點（未修） |
| E6 | `crates/ht-engine/src/main.rs:252, 306` | start_mode 只在啟動時設進 engine | 待處理 | D | 設定熱重載不會改 health 的 start_mode；屬外殼開機模式同步的推導不一致，不是死設定 | — | `e486183` 靜態清點（未修） |
| E7 | `crates/ht-engine/src/main.rs:280-296` | effective_for_factory 凍結啟動設定 | 待處理 | B | 後續熱重載只影響 open_session 的額外套用；和 E10 同屬重建快照問題 | — | `e486183` 靜態清點（未修） |
| E8 | `crates/ht-engine/src/lib.rs:534-539` | Engine::mode() 回 session.mode() 或 Mode::Mixed | 待處理 | A1 | 正在打日文也回 Mixed，不能當目前語言 | — | `e486183` 靜態清點（未修） |
| E9 | `crates/ht-engine/src/lib.rs:923-959` | open_session 後套用 registry.settings_effective | 待處理 | B | 這是新 session 的正確路徑 | — | `e486183` 靜態清點（未修） |
| E10 | `crates/ht-engine/src/lib.rs:1047-1077` | sync_epoch 用 startup factory 重建 session | 待處理 | B | 沒有重套 settings_effective，ja_only 與 rules 回到啟動值 | — | `e486183` 靜態清點（未修） |
| E11 | `crates/ht-engine/src/lib.rs:1163-1166` | lock(&self.shared).start_mode = Some(mode) | 待處理 | A1 | 只有 main 呼叫一次 | — | `e486183` 靜態清點（未修） |
| E12 | `crates/ht-engine/src/lib.rs:1174-1217` | health 組合 start_mode、capabilities，沒有 mode_memory | 待處理 | B | start_mode 與 initial_mode 由 proto 再推一次；待 Q1 | Q1 | `e486183` 靜態清點（未修） |
| E13 | `crates/ht-engine/src/lib.rs:742-760, 832` | 快捷鍵、Alt、Literal 路徑呼叫 clear_ja_lane_grace | 待處理 | E | 外殼與引擎沒送同一事件時 grace 壽命不同 | — | `e486183` 靜態清點（未修） |
| E14 | `crates/ht-engine/src/lib.rs:837-848` | ja_live_idle 後組字變空就回上一個快照 | 保留 | 保留 | idle 空結果防護，目前主要保護日文 live；條件只看 composing 與空 preedit，不判斷語言 | — | `e486183` 靜態清點；待補：`idle_empty_result_keeps_composing`（新增：Idle 空結果保留 preedit） |
| P1 | `crates/ht-proto/src/lib.rs:90-102` | SegmentInfo.mode 字串 zhuyin/japanese/english/mixed | 待處理 | A2 | ht-tsf 只在 mode == japanese 時標 clause，其餘語言語意丟掉；待 Q5 | Q5 | `e486183` 靜態清點（未修） |
| P2 | `crates/ht-proto/src/lib.rs:255-263` | Lang::Zh/Ja/En/Mixed 轉線格式字串 | 待處理 | A3 | Mixed 是有意義的值，外殼沒有對應狀態；待 Q5 | Q5 | `e486183` 靜態清點（未修） |
| P3 | `crates/ht-proto/src/lib.rs:397-408` | Response::Ready 只有 protocol、engine、session、bindings | 待處理 | B | 沒有 info，和 ht-tsf::ensure_open 的讀法不一致；待 Q1 | Q1 | `e486183` 靜態清點（未修） |
| C1 | `crates/ht-core/src/lang.rs:8-11, 18-25` | pub enum Mode { Mixed }；zh/ja/en 全部 parse 成 Mixed | 待處理 | A1 | mode 不再是語言狀態，卻仍在 API、設定與 health | — | `e486183` 靜態清點（未修） |
| C2 | `crates/ht-core/src/segment.rs:74-83` | Script::Bopomofo 給 Zh、Kana 給 Ja、其餘 Mixed | 保留 | 保留 | 強訊號映射本身正確；Han/Latin 缺口由 C34/C39 處理 | — | `e486183` 靜態清點；待補：`script_strong_signal_mapping`（segment 測試：Bopomofo→Zh、Kana→Ja、其他→Mixed） |
| C3 | `crates/ht-core/src/segment.rs:204-214` | Segment::new(start, end, script.mode(), script) | 待處理 | A2 | 強訊號優先的初步分段，和 units[].lang 可能不同 | — | `e486183` 靜態清點（未修） |
| C4 | `crates/ht-core/src/composition.rs:24-39` | enum Lang { Zh, Ja, Literal }；convertible 只認 Zh 與 Ja | 待處理 | A3 | 和 ht_core::Lang 的 En/Mixed 沒有共同介面 | — | `e486183` 靜態清點（未修） |
| C5 | `crates/ht-core/src/composition.rs:44-49` | Zh 用空格接讀音；Ja 與 Literal 直接串接 | 待處理 | A3 | 讀音格式語言特定，但 Literal 與 Ja 共用分支是待處理的型別缺口；A3 拆成顯式分支 | — | `e486183` 靜態清點（未修） |
| C6 | `crates/ht-core/src/session/mod.rs:135-139, 846-848, 1126-1130` | pub mode: Mode、mode() 回 config.mode、set_mode 清組字後改 config.mode | 待處理 | A1 | runtime 沒有任何路徑因 mode 分支，set_mode 是空操作 | — | `e486183` 靜態清點（未修） |
| C7 | `crates/ht-core/src/session/mod.rs:875-885` | in_zh_lane 看 zh_lane；in_ja_lane 看 ja_run 或 config.ja_only | 待處理 | A2 | 核心真正的語言權威，但沒有對外快照欄位 | — | `e486183` 靜態清點（未修） |
| C8 | `crates/ht-core/src/session/mod.rs:1257-1266` | committed_is_japanese 只看 Script::Kana 或 segment.mode == Ja | 待處理 | A2 | 純漢字日文不會算日文，grace 不會重裝；待 Q7 | Q7 | `e486183` 靜態清點（未修） |
| C9 | `crates/ht-core/src/session/mod.rs:1288-1312` | commit 後 ja_lane_grace = 文字是否日文 | 待處理 | E | 讓下一個小寫字母延續日文，是跨 commit 歷史狀態；待 Q7 | Q7 | `e486183` 靜態清點（未修） |
| C10 | `crates/ht-core/src/session/mod.rs:1084-1091` | in_zh_lane 或 in_ja_lane 或 literal_tail 非空時大寫走字面尾巴 | 待處理 | A2 | 同一件事用兩個 lane 加一個字面旗標；原本的 N6 是同檔同行為，已併入本項 | — | `e486183` 靜態清點（未修） |
| C11 | `crates/ht-core/src/session/core.rs:509-517` | ja_lane_grace 且下一個鍵是小寫 ASCII 時改走混打 | 待處理 | E | grace 只在 press() 入口清理，非 press 事件要引擎補清；待 Q7 | Q7 | `e486183` 靜態清點（未修） |
| C12 | `crates/ht-core/src/session/core.rs:521-539` | route_char 回 Fast(ZH/JA)、Literal 或 Fallback | 待處理 | C | 只有唯一 Claim 走 fast，其餘退回 legacy，兩條決策可能不同 | — | `e486183` 靜態清點（未修） |
| C13 | `crates/ht-core/src/session/core.rs:566-587` | InputContext 帶 zh_lane、ja_lane、ja_only 與 active | 待處理 | A2 | ja_only 讓 ja_lane 永遠 true、active 永遠 JA；待 Q6 | Q6 | `e486183` 靜態清點（未修） |
| C14 | `crates/ht-core/src/session/core.rs:591-597` | legacy 路徑固定 in_ja_lane 優先，其次注音 | 待處理 | C | 和 router 的 Claim 優先序不同 | — | `e486183` 靜態清點（未修） |
| C15 | `crates/ht-core/src/session/core.rs:600-624` | 日文 lane 逐鍵 press_char_ja，Rejected 就 leave_ja_run_for_mixed | 待處理 | C | Rejected 會把整段按鍵交回混打重算 | — | `e486183` 靜態清點（未修） |
| C16 | `crates/ht-core/src/session/core.rs:627-655, 770-830` | mixed_zh_lane_starts 與 continues 決定是否開始或延續注音 lane | 待處理 | C | starts 只看注音鍵與空狀態；continues 另看英詞前綴、重複類別、標點 | — | `e486183` 靜態清點（未修） |
| C17 | `crates/ht-core/src/session/core.rs:841-881` | materialize_zh_lane 把整段注音按鍵重播進 AsciiInput | 待處理 | C | 注音打不成時整段重推，是日中英交界重判來源 | — | `e486183` 靜態清點（未修） |
| C18 | `crates/ht-core/src/session/core.rs:887-919` | flush_zh_lane_for_mixed 重播已完成音節與字面 | 待處理 | C | 和 C17 是兩份幾乎相同的清理流程 | — | `e486183` 靜態清點（未修） |
| C19 | `crates/ht-core/src/session/core.rs:1323-1338` | in_ja_lane 且 ascii 空、live 為 None 時走日文候選套用 | 待處理 | A2 | 同一個是否日文在三處重複問 | — | `e486183` 靜態清點（未修） |
| C20 | `crates/ht-core/src/session/core.rs:1690-1706` | 非 zh/ja lane 且 english_autocomplete 才給英文補全 | 待處理 | C | 英文補全只存在於非 lane 狀態 | — | `e486183` 靜態清點（未修） |
| C21 | `crates/ht-core/src/session/core.rs:1784-1798` | Enter 時非 lane 才 ascii.flush，並用 grace_for_commit 決定 ja | 待處理 | C | ja_lane_grace 是跨 commit 的歷史狀態；待 Q7 | Q7 | `e486183` 靜態清點（未修） |
| C22 | `crates/ht-core/src/session/core.rs:1813-1836` | prepare_ja_conversion 只認 in_ja_lane | 待處理 | C | 不認畫面片段是否已有日文；待 Q6 | Q6 | `e486183` 靜態清點（未修） |
| C23 | `crates/ht-core/src/session/core.rs:2076-2136` | 左右鍵用 zh_lane、candidate_window、navigating 決定移候選或游標 | 待處理 | C | 三者任一 stale，箭頭就走錯分支 | — | `e486183` 靜態清點（未修） |
| C24 | `crates/ht-core/src/session/core.rs:2534-2562` | clear_composition 同時清 ja_run、ja_lane_grace、ja_run_keys、zh_lane | 待處理 | C | commit、cancel、reset 都走這裡，下一個鍵重新推斷 | — | `e486183` 靜態清點（未修） |
| C25 | `crates/ht-core/src/session/units.rs:209-244` | 畫面全 ASCII 時每個字都是 Lang::En | 待處理 | A2 | ASCII 字面在日文 lane 也會先被標 En，後面才靠 composition 覆蓋 | — | `e486183` 靜態清點（未修） |
| C26 | `crates/ht-core/src/session/units.rs:285-341` | literal 用 Lang::Mixed，literal_tail 用 Lang::En | 待處理 | A3 | 同為字面，兩個欄位給不同 Lang | — | `e486183` 靜態清點（未修） |
| C27 | `crates/ht-core/src/session/units.rs:349-410, 464-473, 745-765` | 先看 zh/ja lane 與畫面字元種類，再看 composition.lang 決定 unit 語言 | 待處理 | A2 | 兩套判斷疊在一起 | — | `e486183` 靜態清點（未修） |
| C28 | `crates/ht-core/src/session/units.rs:490-496, 1156-1160` | 刪除與合併日文 unit 需要 lang == Ja 且 meta 不是 Literal/Unknown | 待處理 | A2 | 單看 lang 會誤刪 | — | `e486183` 靜態清點（未修） |
| C29 | `crates/ht-core/src/session/segments.rs:99-109, 131-138, 471-477` | literal_tail 固定 Lang::En/Latin；游標依 lane 換 Cell/Byte/Rune；日文 lane 數字不是聲調 | 待處理 | A2 | 字面尾巴與 lane 的游標語意不同 | — | `e486183` 靜態清點（未修） |
| C30 | `crates/ht-core/src/session/mixed.rs:1183-1194` | trailing_literal_english 看最後片段是否 En/Latin 且全小寫 | 待處理 | E | 用上一次切分結果決定這一次 | — | `e486183` 靜態清點（未修） |
| C31 | `crates/ht-core/src/session/mixed.rs:1201-1238` | try_japanese_run 要求兩個以上小寫、非注音、非英文詞前綴、可完整 kana | 待處理 | E | 和 DP 切分是兩套條件 | — | `e486183` 靜態清點（未修） |
| C32 | `crates/ht-core/src/session/mixed.rs:1240-1250, 2831-2841, 3108-3123` | leave_empty_japanese_run、套候選後清 ja_run、leave_ja_run_for_mixed 重播 | 待處理 | E | 一條只清 lane，一條清空後重播整串按鍵 | — | `e486183` 靜態清點（未修） |
| C33 | `crates/ht-core/src/session/mixed.rs:1444-1445` | 候選 target 的 ja 與 zhuyin 由 units[].lang 與 meta 反推 | 待處理 | A2 | 用顯示 unit 反推語言，再交給候選套用 | — | `e486183` 靜態清點（未修） |
| C34 | `crates/ht-core/src/session/mixed.rs:3458-3532` | plan_latin_text 用 plan_input、visible_plans、長 run 只看尾巴 | 待處理 | A2 | 這是 segments[].mode 的真正來源 | — | `e486183` 靜態清點（未修） |
| C35 | `crates/ht-core/src/session/mixed.rs:3540-3576` | plans 全部是 Zh 才保留注音鏈 | 待處理 | A2 | 尾巴字母會拖累前面的注音鏈 | — | `e486183` 靜態清點（未修） |
| C36 | `crates/ht-core/src/session/mixed.rs:3781-3793` | literal_plan 固定 mode=En、script=Latin | 保留 | 保留 | 固定 En/Latin 是字面顯示定義，不受 C26 的 Mixed 欄位影響；C26 修好也不必改本項 | — | `e486183` 靜態清點；待補：`literal_plan_is_en_latin`（新增：literal_plan 固定 En/Latin） |
| C37 | `crates/ht-core/src/mixed.rs:2505-2630, 3207-3388` | build_atoms 初始語言（注音 Some(Zh)、symbol None）、group_words、resolve_han、resolve_symbols、merge_atoms 先留 Han 的 None 再依鄰居補語言 | 待處理 | A2 | 2505-2630 的注音強訊號由 C2 覆蓋、Latin 由 C39 覆蓋；Han 與 symbol 的 None 仍待統一 | — | `e486183` 靜態清點（未修） |
| C38 | `crates/ht-core/src/mixed.rs:3089-3100` | latin_piece 先排除全形、大寫、非純小寫，再排除英文詞 | 待處理 | A2 | 英文詞表、學過詞、長度上限只在這裡，和 C31 不同 | — | `e486183` 靜態清點（未修） |
| C39 | `crates/ht-core/src/mixed_latin.rs:36-62, 855-860` | SplitLang 只有 Ja/Zh/En；reconstruct 的 current 映射到三者之一 | 待處理 | A3 | SplitLang 沒有 Mixed，Lang::Mixed 無法表達 | — | `e486183` 靜態清點（未修） |
| C40 | `crates/ht-core/src/mixed_latin.rs:1054-1068` | split 對 Ja/Zh/En 做 Viterbi 評分 | 待處理 | A2 | 畫面 segments[].mode 主要由此決定，和 ja_run 無關 | — | `e486183` 靜態清點（未修） |
| C41 | `crates/ht-core/src/session/composition_model.rs:328-338, 365-370` | UnitMeta 轉顯示語言；Literal 映射 Mixed/Latin，其餘 Ja/Kana | 待處理 | A3 | Literal 和 units.rs 的 Lang::En 字面不一致；待 Q5 | Q5 | `e486183` 靜態清點（未修） |
| C42 | `crates/ht-core/src/personal/language.rs:155-238` | strong_script_language、latin_text、hint、previous、primary_language 決定學習語言 | 待處理 | A2 | 用上一個語言與學過的主要語言當 fallback，和即時 segment 不同；待 Q3 | Q3 | `e486183` 靜態清點（未修） |
| C43 | `crates/ht-core/src/session/command.rs:42-71` | apply_config 換 config 與 style，保留目前組字 | 待處理 | C | ja_only 立即改變 in_ja_lane，但組字片段仍標舊語言 | — | `e486183` 靜態清點（未修） |
| T1 | `crates/ht-tsf/src/session.rs:1044-1064` | initial_mode 只認 english 與 zhuyin；japanese 回 None | 待處理 | A2 | 外殼沒有日文模式 | — | `e486183` 靜態清點（未修） |
| T2 | `crates/ht-tsf/src/session.rs:1212, 1279, 1286` | 新 Session 的 english=false、mode_known=false | 待處理 | B | 每個新 Session 都從中文開始 | — | `e486183` 靜態清點（未修） |
| T3 | `crates/ht-tsf/src/session.rs:1459-1509` | mode_known 後 learn_mode 直接 return；第一次成功回應才學中英模式 | 待處理 | B | 設定改 start_mode 也不會再套 | — | `e486183` 靜態清點（未修） |
| T4 | `crates/ht-tsf/src/session.rs:1646-1674` | ensure_open 從 reply.info 讀 mode_memory、start_mode 與能力 | 待處理 | B | Ready 沒有 info，重連後能力全清成 false；待 Q1 | Q1 | `e486183` 靜態清點（未修） |
| T5 | `crates/ht-tsf/src/session.rs:1917-1934` | 回覆套用時 s.english = want_english，mode_known = true | 待處理 | D | 核心片段語言被丟掉，外殼模式強制覆蓋；待 Q2 | Q2 | `e486183` 靜態清點（未修） |
| T6 | `crates/ht-tsf/src/session.rs:1951-1964` | reset 時 english_state 清空；shared 才清 mode_known | 待處理 | B | shared 永遠 false，english 與 mode_known 都保留；待 Q1 | Q1 | `e486183` 靜態清點（未修） |
| T7 | `crates/ht-tsf/src/session.rs:2144-2155` | toggle 只翻 self.english 並設 mode_known | 待處理 | D | 純本機翻轉，沒有 IPC，引擎不知道；待 Q2 | Q2 | `e486183` 靜態清點（未修） |
| T8 | `crates/ht-tsf/src/session.rs:320, 370-372` | Snapshot.english 由外殼補；composing 由內容推導 | 待處理 | D | 兩個旗標來源不同 | — | `e486183` 靜態清點（未修） |
| T9 | `crates/ht-tsf/src/session.rs:475` | segment.mode == japanese 時 style=clause，其餘 normal | 待處理 | A3 | 文節樣式只對日文有意義；但字串比較要等 Q5 決定是否改 enum；待 Q5 | Q5 | `e486183` 靜態清點（未修） |
| T10 | `crates/ht-tsf/src/session.rs:1072-1090` | info 的 tone_mark_keys 或 mixed_input 決定沒組字時是否交引擎 | 待處理 | C | mixed_input 在引擎已固定 true | — | `e486183` 靜態清點（未修） |
| T11 | `crates/ht-tsf/src/service.rs:690-695, 773-818` | toggle_mode 與 langbar 只讀 session.english；英文時 learn_mode 跳過 health | 待處理 | D | 切換只改外殼；待 Q2 | Q2 | `e486183` 靜態清點（未修） |
| T12 | `crates/ht-tsf/src/service.rs:1290, 1586-1610, 1676-1685, 2022-2028` | english 與 composing 決定按鍵與停頓是否進引擎 | 待處理 | C | 兩個布林決定整條路徑 | — | `e486183` 靜態清點（未修） |
| T13 | `crates/ht-tsf/src/service.rs:2205, 2235-2244, 2981-2992, 3052-3064` | wants_key、OnKeyDown、english_key_policy 各自判斷 english | 待處理 | C | composing 只要一邊 stale 就不一致；待 Q2 | Q2 | `e486183` 靜態清點（未修） |
| T14 | `crates/ht-tsf/src/route.rs:34-54`（已刪；決策搬到 `crates/ht-engine/src/host/route.rs` 的 `english_route`） | english_route：非英文 Key、未組字 Host、navigating Key、printable Literal | 待處理 | C | 少數集中良好的判斷，但依賴呼叫端傳對旗標 | — | `e486183` 靜態清點（未修） |

## 4 稽核沒列到的項目（逐檔補）

`N1`–`N32` 共 31 列；`N6` 與 `C10` 同檔、同行、同行為，已併入 `C10`，不另列。其餘每一列都在原 86 項之外，且會直接影響「這是什麼語言」或「這一鍵屬於哪個語言」。

| ID | 檔案:行 | 判斷式 | 狀態 | 階段 | 備註 | blocked-by | 證據 |
|---|---|---|---|---|---|---|---|
| N1 | `crates/ht-core/src/session/key_policy.rs:228-236` | space_lane 固定 zh > ja > mixed 優先 | 待處理 | C | 空白語意只由 lane 旗標決定；segments 已是日文但 ja_run=false 時走 Mixed | — | `e486183` 靜態清點（未修） |
| N2 | `crates/ht-core/src/session/key_policy.rs:361-432` | delete_unit_at 依 literal、zh、ja、mixed 的順序決定刪除路徑 | 待處理 | C | 刪除行為是語言分支的串聯，不是單一 unit 所有權 | — | `e486183` 靜態清點（未修） |
| N3 | `crates/ht-core/src/session/core.rs:485-501` | 注音 lane 的撇號先 flush 注音，再接鍵盤中文標點 | 待處理 | C | 同一鍵在注音 lane 變中文標點、在其他 lane 不是 | — | `e486183` 靜態清點（未修） |
| N4 | `crates/ht-core/src/session/core.rs:633-640` | 注音 lane 直接收到漢字或非鍵盤 ASCII 標點時當字面 | 待處理 | C | 不經注音狀態機，避免整段重播 | — | `e486183` 靜態清點（未修） |
| N5 | `crates/ht-core/src/session/core.rs:662-665` | 一般英數路徑收到漢字時直接 push_literal | 待處理 | C | 漢字永遠是字面，不進英文或日文推斷 | — | `e486183` 靜態清點（未修） |
| N7 | `crates/ht-core/src/session/mixed.rs:356-387` | long_run_zh_boundary 要求前段 >= 24 且全小寫，才把尾端切成注音音節 | 待處理 | E | 用長度與小寫當語言證據 | — | `e486183` 靜態清點（未修） |
| N8 | `crates/ht-core/src/session/mixed.rs:2831-2897` | 套候選後用 action.insert 是否含 kana、han 決定 unit.lang 與 meta | 待處理 | A2 | 語言標籤由插入字面內容反推 | — | `e486183` 靜態清點（未修） |
| N9 | `crates/ht-core/src/session/mixed.rs:3183-3203` | AsciiPiece::Zh 給 Zh/Bopomofo、Literal 給 En/Latin；pending 用 text==pending 判斷 | 待處理 | A2 | 同一份按鍵流的語言標籤分散在 legacy rebuild | — | `e486183` 靜態清點（未修） |
| N10 | `crates/ht-core/src/session/mixed.rs:3942` | apply_latin_split 產生的每個 Segment 都固定 Script::Latin | 待處理 | A3 | mode 可能是 Ja/Zh，script 卻是 Latin，和 segment 契約不一致 | — | `e486183` 靜態清點（未修） |
| N11 | `crates/ht-core/src/mixed_latin.rs:440-446` | 分數相同時 lang_rank 固定 Ja > Zh > En | 待處理 | A2 | 語言優先序寫死在切分器 | — | `e486183` 靜態清點（未修） |
| N12 | `crates/ht-core/src/mixed_latin.rs:500-504` | whole_romaji_word 用 default Config 且不傳 lexicon 判斷完整羅馬字 | 待處理 | A2 | 和 try_japanese_run 的英文詞與設定不同步 | — | `e486183` 靜態清點（未修） |
| N13 | `crates/ht-core/src/mixed_latin.rs:507-521` | has_known_english_word 只接受小寫且長度 >= 3 的詞 | 待處理 | A2 | 小寫被直接當成英文證據 | — | `e486183` 靜態清點（未修） |
| N14 | `crates/ht-core/src/mixed_latin.rs:535-543` | run_start/run_end 只把小寫 ASCII 視為同一 Latin run | 待處理 | A2 | 大寫會中斷 run，語言切分取決於大小寫 | — | `e486183` 靜態清點（未修） |
| N15 | `crates/ht-core/src/composition.rs:507-539` | replace_zh_pending_tail 無條件把尾端片段標 Lang::Zh | 待處理 | A3 | pending 內容是什麼都標注音 | — | `e486183` 靜態清點（未修） |
| N16 | `crates/ht-core/src/composition.rs:928-934` | lang_order 固定 Zh=0、Ja=1、Literal=2 | 待處理 | A3 | 語言軸排序本身是定義，但沒有文件化也沒有和 ht_core::Lang 共用；A3 收斂成單一排序函式 | — | `e486183` 靜態清點（未修） |
| N17 | `crates/ht-core/src/session/backends.rs:41-66, 96-148` | 轉換後端依 run.lang 分派；Zh/Ja/Literal 各自拒收其他語言 | 待處理 | A3 | 依 Lang 分派是正確架構，但缺集中註冊，Literal 也只在 Composite 回 Unsupported；A3 補介面 | — | `e486183` 靜態清點（未修） |
| N18 | `crates/ht-core/src/ja/input.rs:390-400` | RomajiInput 只收可列印 ASCII，進狀態機前一律 to_ascii_lowercase | 待處理 | E | 大寫 A 在日文狀態機被當成 a | — | `e486183` 靜態清點（未修） |
| N19 | `crates/ht-core/src/ja/decode.rs:217-225` | conversion 把每個文節都標 Lang::Ja、Script::Kana | 待處理 | A2 | 詞面可能是英文、數字或符號，仍被標日文 | — | `e486183` 靜態清點（未修） |
| N20 | `crates/ht-core/src/ja/live.rs:2489-2491` | is_kana_clause 用 surface == reading 判定かな文節 | 保留 | 保留 | 日文轉換內部的かな判定，不是全域語言判定 | — | `e486183` 靜態清點；待補：`is_kana_clause_surface_equals_reading`（新增：かな文節判定） |
| N21 | `crates/ht-core/src/ja/live.rs:1822-1843` | lock_complete_kana_words 只鎖兩個單位以上且詞典完整的かな詞 | 保留 | 保留 | 日文轉換的鎖定策略 | — | `e486183` 靜態清點；待補：`lock_complete_kana_words_two_units`（新增：完整かな詞才鎖） |
| N22 | `crates/ht-core/src/ja/personal.rs:1099-1124, 1215-1216` | hiragana_reading 與 katakana_surface 決定是否給學習加成；套用點在 1215-1216 的判斷與 return 0.0 | 保留 | 保留 | 日文學習的語言特定加成規則 | — | `e486183` 靜態清點；待補：`hiragana_reading_katakana_surface_no_bonus`（擴充 ja personal 測試） |
| N23 | `crates/ht-core/src/ja/rewrite.rs:539-548, 633-658` | has_kana 決定產生平假名、片假名、半角かな候選；另用 ASCII/全形 predicate 決定英數候選 | 保留 | 保留 | 日文改寫候選本來就依書寫系統 | — | `e486183` 靜態清點；待補：`rewrite_kana_candidates_gate`（擴充 rewrite 測試） |
| N24 | `crates/ht-core/src/session/mixed.rs:1147-1177` | learn_zh_lane_languages 只從注音音節記 Zh 語言證據 | 待處理 | A2 | 同一份學習管線對 ja lane 沒有對稱入口 | — | `e486183` 靜態清點（未修） |
| N25 | `crates/ht-core/src/session/mixed.rs:3630-3633` | 尾碼長度 > 24 且全 ASCII 時直接凍結成英文字面 | 待處理 | E | 長度與 ASCII 被當成語言證據 | — | `e486183` 靜態清點（未修） |
| N26 | `crates/ht-tsf/src/session.rs:1402-1407` | maybe_refresh_bindings 在英文模式直接 return | 待處理 | E | 英文模式不能更新 bindings，和其他模式行為不同 | — | `e486183` 靜態清點（未修） |
| N27 | `crates/ht-tsf/src/service.rs:399-410` | shift_literal_key 只在非英文、組字中、非空白時成立 | 待處理 | D | 中文的 Shift 字面與英文 raw 是兩條規則 | — | `e486183` 靜態清點（未修） |
| N28 | `crates/ht-tsf/src/service.rs:421-427` | ctrl_punct_key 在英文模式直接回 None | 待處理 | D | 同一組 Ctrl 標點在中文可用、英文不可用 | — | `e486183` 靜態清點（未修） |
| N29 | `crates/ht-tsf/src/service.rs:2060-2073` | commit_before_host_key 在英文模式只處理 PageUp/PageDown | 待處理 | D | 英文模式把其他宿主鍵直接放行；函式從 2060 開始 | — | `e486183` 靜態清點（未修） |
| N30 | `crates/ht-tsf/src/service.rs:416-419` | convert_key 只看 japanese_named 與引擎 capability，不看外殼模式 | 保留 | 保留 | F6-F10 不再依外殼日文模式，是刻意設計 | — | `e486183` 靜態清點；待補：`convert_keys_follow_capability`（現有 service 測試） |
| N31 | `crates/ht-tsf/src/service.rs:1916-1918` | test_simplified_hotkey 在英文模式回 false | 待處理 | D | 簡體快捷鍵只在中文模式可用 | — | `e486183` 靜態清點（未修） |
| N32 | `crates/ht-core/src/session/mixed.rs:1861-1870` | 候選 target 只接受全字面、全日文 kana、全注音或單一 unit | 待處理 | A2 | 用 unit.lang 與 meta 的組合決定可否形成語言 target | — | `e486183` 靜態清點（未修） |

### 4.1 逐檔理由

- `session/key_policy.rs`：空白與刪除是使用者最常遇到的語言邊界，但稽核只列了 `core.rs` 的按鍵入口。`space_lane()` 與 `delete_unit_at()` 各自用 lane 串聯決定行為（N1、N2）。
- `session/core.rs`：注音 lane 的撇號、漢字、非鍵盤標點，以及一般路徑的漢字，都直接繞過狀態機（N3–N5）；這是「看到漢字就當字面」的硬編碼。大寫字母在 zh/ja lane 被強制接字面已併入 C10。
- `session/mixed.rs`：長小寫前綴才能切尾端注音（N7）、候選插入用 `is_kana`/`is_han` 反推語言（N8）、legacy rebuild 的 `AsciiPiece` 映射（N9）、`apply_latin_split` 固定 `Script::Latin`（N10）、注音 lane 學習沒有日文對稱入口（N24）、長 ASCII 尾碼凍結（N25）、候選 target 只接受全かな／全注音／單一 unit（N32）。
- `mixed_latin.rs`：分數 tie-break 的語言順序（N11）、`whole_romaji_word` 用預設 Config（N12）、英文詞只認小寫且 >= 3 字（N13）、Latin run 只認小寫（N14）。
- `composition.rs`：注音 pending 尾端無條件標 `Lang::Zh`（N15）；`lang_order` 固定語言軸（N16，A3 收斂）。
- `session/backends.rs`：轉換後端只看 `run.lang`（N17，A3 補集中註冊與 Literal 介面）。
- `ja/input.rs`：羅馬字狀態機把所有按鍵轉小寫（N18），大寫在日文路徑失去意義。
- `ja/decode.rs`：轉換結果的每個文節都標 `Lang::Ja`/`Script::Kana`（N19），英文或數字詞面也被標日文。
- `ja/live.rs`：用 `surface == reading` 判定かな文節（N20）、只鎖完整かな詞（N21）；兩者都是日文轉換內部策略，保留但需測試。
- `ja/personal.rs`：平假名讀音配片假名詞面不給學習加成（N22），是語言特定的學習規則。
- `ja/rewrite.rs`：`has_kana` 決定かな候選，ASCII／全形 predicate 決定英數候選（N23）。
- `ht-tsf/src/session.rs`：英文模式跳過 bindings 更新（N26）；這是外殼語言模式直接改變 IPC 行為。
- `ht-tsf/src/service.rs`：Shift 字面（N27）、Ctrl 標點（N28）、送出前 host key（N29）、轉換鍵 capability（N30，保留）、簡體快捷鍵（N31）都各自再判斷一次 `english`。

## 5 分組

- 每列只歸一個主要分組；跨組的次要風險寫在備註。
- `死設定`：有設定、預設或寫回路徑，但沒有 runtime 讀者，或同一預設有兩份。
- `死 API`：呼叫後不會改變語言行為的 API、欄位或協議值。
- `重複判斷`：同一個語言問題有兩條以上決策路徑（例如 lane、segment、unit、候選各判一次）。
- `歷史旗標`：跨按鍵或跨 commit 保留的舊狀態，必須靠事件清理。
- `重連重置`：重連、重建、換 session 後狀態回到預設或掉能力。
- `推導不一致`：顯示、按鍵、候選、學習用不同推導，對同一串輸入給不同語言。

### 死設定（9）

S1、S3、S9、S10、S11、I1、E1、E4、E11

### 死 API（4）

E8、P3、C1、C6

### 重複判斷（52）

S2、S6、S7、P1、P2、C2、C3、C4、C7、C8、C10、C12、C13、C16、C19、C20、C21、C22、C23、C25、C27、C28、C29、C33、C34、C35、C37、C38、C39、C40、C41、C42、C43、T1、T8、T9、T10、T11、T12、T13、T14、N1、N2、N12、N16、N17、N23、N27、N28、N29、N30、N31

### 歷史旗標（16）

S4、S5、E13、E14、C9、C11、C24、C30、C31、C32、T5、T6、T7、N18、N22、N26

### 重連重置（7）

E7、E9、E10、E12、T2、T3、T4

### 推導不一致（29）

S8、E2、E3、E5、E6、C5、C14、C15、C17、C18、C26、C36、N3、N4、N5、N7、N8、N9、N10、N11、N13、N14、N15、N19、N20、N21、N24、N25、N32

## 6 不該再出現的寫法（review 用）

1. 不得用 `Mode`、`Session::mode()` 或 `Engine::mode()` 回答「目前是什麼語言」；`Mode::Mixed` 只能是相容值。
   檢查：`rg -n '\bMode::(Zh|Ja|En)\b|Session::mode\(|Engine::mode\(' crates --glob '*.rs' --glob '!crates/ht-cli/**' --glob '!**/tests/**' --glob '!**/benches/**'`。允許：`lang.rs` 的 `Mode::parse`、`ht-proto` 的 `mode_name`、A1 完成前的 `Engine::mode`（`ht-engine/src/lib.rs:537`），以及檔案內 `#[cfg(test)]`；`ht-cli` 的 `NeuralMode`／`LeftMode`／`FuzzyMode` 不在 pattern 內。
2. 不得在單一推導函式以外直接寫 `base`、`segments`、`literal_tail`；owner 只限 `session` module 的推導函式（見下面清單）。
   檢查：`rg -n 'self\.(base|segments|literal_tail)\s*=' crates/ht-core/src/session`。現況 30 個命中只允許落在這些函式：`rebuild`、`rebuild_zh`、`rebuild_ja`、`rebuild_mixed_legacy`、`apply_latin_split`、`apply_live_plan`、`apply_ja_literal_unit`、`apply_literal_token`、`apply_ja_model`、`refresh_ja_live`、`delete_literal_tail_rune`、`delete_literal_unit_visible`、`remove_prefix_text`、`replace_prefix_text`；不在清單就 fail。區域變數 `let base`、`let segments` 不在此限。
3. 不得用小寫字母、ASCII 長度或 `is_ascii_lowercase()` 直接推斷語言；大小寫只能是輸入形式。
   檢查：`rg -n 'is_ascii_lowercase|to_ascii_lowercase|is_ascii_uppercase' crates --glob '*.rs'`。例外：`ja/input.rs:397` 的按鍵正規化、`keys.rs` 的 printable 判定、`mixed_latin.rs` 的 run 邊界（A2 前的現況，需列在該列備註）。
4. 不得用畫面字元種類（かな、注音、Han）單獨決定 `unit.lang`；允許 `Script::mode()` 的強訊號映射（C2）與明示的 `composition.lang`，其他組合都算違規。
   檢查（只掃 `unit.lang` 的指派）：`rg -n '(unit|item)\.lang\s*=[^=]|lang:\s*Lang::' crates/ht-core/src/session crates/ht-core/src/composition.rs`。現況 15 個命中只允許：`mixed.rs:2683/2742/2755`（候選 target，C33）、`mixed.rs:2864/2885`（候選套用，N8）、`core.rs:1211/1242/1253/1263/1415`（ja model，C41）、`units.rs:203`（set_unit_override）、`units.rs:233`（C25）、`units.rs:666`（C26 fallback）、`backends.rs:178/204`（測試 fixture）。比較行（`unit.lang == ...`）另由 C27／C28 覆蓋，不在此 gate。
5. 不得在 `Lang` 與 `composition::Lang` 之間新增手寫 `match`；轉換只能集中在一個 module。
   檢查：`rg -n 'Lang::(Zh|Ja|En|Mixed|Literal)\s*=>' crates --glob '*.rs'`；只允許轉換 module 與既有 C4／C5／C41 列出的位置，新增命中直接在 review 退回。
6. 不得新增沒有生產者的設定（`mode_memory` 類）；設定、health、`Ready` 三處的能力集合必須相同。
   檢查：對 settings spec 的每個 key 跑 `rg -n '"<key>"' crates --glob '*.rs'`，至少要有一個生產者與一個 runtime 消費者；`mode_memory`、`ja_input_method` 目前是反例，修完前不得新增同類欄位。
7. 不得在重連或 `sync_epoch()` 用啟動 factory 的設定快照；必須重套 `settings_effective`。
   檢查：`rg -n 'factory\(\)|effective_for_factory' crates/ht-engine/src`；重建路徑必須同時出現 `settings_effective` 或 `session_config`。
8. 不得用 `reply["info"][...]` 讀 `Ready` 沒有的欄位；`Ready` 要嘛帶同一份 health，要嘛明確標成 optional。
   檢查：`rg -n 'reply\["info"\]' crates/ht-tsf/src`；每個 key 都要能在 `Response::Ready` 或 health schema 找到生產者。
9. 不得用單一 `text.chars().any(kana)` 判定「這次 commit 是日文」；純漢字日文也必須有表示。
   檢查：`rg -n 'committed_is_japanese|chars\(\).*Kana|Script::Kana' crates/ht-core/src/session/mod.rs`；commit 語言必須和 `current_lang()` 同一來源。
10. 不得在外殼直接翻轉 `english` 而不送同步事件；若英文模式永遠是 raw，必須在協議與文件中寫死。
   檢查：`rg -n 'self\.english\s*=|fn toggle' crates/ht-tsf/src/session.rs`；每個寫入點要對應 Q2 的決策與測試。
11. 不得在切分器寫死語言優先序（Ja > Zh > En）而不留下理由與可調整點。
   檢查：`rg -n 'lang_rank|LANGS|switch_cost|ja_word_bonus' crates/ht-core/src/mixed_latin.rs`；門檻與順序要有 corpus 測試。
12. 不得用 `segment.mode == "japanese"` 這種字串比較決定樣式或能力；要用 enum 或 capability 旗標。
   檢查：`rg -n 'mode == "(japanese|zhuyin|english|mixed)"' crates --glob '*.rs'`；命中要對應 Q5。
13. 不得讓同一件事在 `wants_key`、`OnKeyDown`、`english_key_policy` 各判斷一次 `english`／`composing`；只能有一個路由函式。
   檢查：`rg -n 'english_route|english_key_policy|wants_key' crates/ht-tsf/src/service.rs`；新增分支要接在同一個 `english_route` 之後。
14. 不得把測試期望只放在資料包；golden 的 `cases.json` 與 `expected/*.jsonl` 必須跟程式一起進版控。
    檢查：`rg --files testdata/golden | wc -l` 應為 51，且 `git status --short testdata/golden` 在提交後是空的；資料包腳本不得再 staging `ht-testdata/golden`。

## 7 六條驗收條件

1. **單一語言權威**：對外有唯一 `current_lang()`（回 `Zh`/`Ja`/`En`/`Mixed`），`Mode` 不再出現在任何語言分支；`in_zh_lane()`、`in_ja_lane()` 只回報輸入 lane，不被當成語言答案。驗收：第 6 節第 1 條 grep 只剩允許例外。
2. **型別與映射單一**：`ht_core::Lang` 與 `composition::Lang` 只有一組 `From` 轉換；`grep` 不到第二份手寫 `Lang::Zh => ...` 映射。驗收：第 6 節第 5 條 grep 與 roundtrip 測試。
3. **設定與協議單一路徑**：`start_mode`、`mode_memory`、`primary_language` 各只有一個生產者與一個消費者；`Ready` 與 health 回同一份能力集合；重連後 F6–F10、Convert、簡體能力不掉。驗收：Q1 決策落地，且 `reply["info"]` 每個 key 都有生產者。
4. **重建不重置**：`sync_epoch()`、`open_session()`、換欄位與新 session 都重套 `settings_effective`；重建前後的 `current_lang()` 與 capabilities 相同。驗收：B 階段整合測試與第 6 節第 7 條 grep。
5. **路由與推導一致**：`try_japanese_run()`、`mixed_latin::split()`、`plan_latin_text()` 共用同一個 Latin-run 判斷；同一串按鍵的 `segments[].mode`、`units[].lang`、`in_ja_lane()` 不得互相矛盾。驗收：C 階段邊界 corpus 與 A2 的 `current_lang()` 測試。
6. **清單歸零**：本表所有項目狀態不是 `待處理` 或 `進行中`；`部分完成` 需列出剩餘子行為；`保留` 每項都有理由與明確的待補測試名稱或方向；第 6 節的禁則在 review 與 grep 檢查中零命中。

## 8 待確認與影響

每一題都要有決策；決策前，受影響列以 `blocked-by` 標記，備註寫「待 Qn」。

| Q | 問題 | 若答案是 A | 若答案是 B | 影響 ID |
|---|---|---|---|---|
| Q1 | `mode_memory=shared` 是否仍是產品需求？ | 是：`HealthInfo::as_info()` 補送 `mode_memory`，`Ready` 帶同一份 info；TSF `shared` 才有生產者。 | 否：刪 settings 欄位與 spec，刪 TSF `shared` 分支與 `mode_known` 重設；`Ready` 仍要補 info。 | S1、S9、S10、T4、T6、E12、P3 |
| Q2 | 外殼英文模式是否永遠只走 raw？ | 是：`toggle()` 不送 IPC，文件與測試寫死 raw；T5／T7／T11／T13 保留現狀但補註解。 | 否：新增 `lang_hint`／`set_mode` 事件，`toggle()` 送 core；T5／T7／T11／T13 改讀同步結果。 | T5、T7、T11、T13 |
| Q3 | `primary_language` 是否支援 zh/ja 以外的語言？ | 是：S6 改一般語言 enum、S7 停止把未知值折成 zh、E2 對應多語言、C42 加語言命名空間。 | 否：S6／S7 只保留 zh/ja，其他值在讀檔時明確報錯或記錄，E2／C42 文件化。 | S6、S7、E2、C42 |
| Q4 | macOS 的 `start_mode=english` 被忽略是平台限制還是 bug？ | 平台限制：S8 文件化與 UI 說明，E3 保持現狀。 | Bug：修 `start_mode_locked`，S8／E3 加 macOS 測試，health 的 start_mode 要跟著改。 | S8、E3 |
| Q5 | `SegmentInfo.mode` 能否改 enum 或新增值？ | 能：P1／P2 改 enum 並升 protocol，T9 改 enum 比較，C41 的映射一起改。 | 不能：P1／P2 保持字串，T9 的字串比較列為例外並加註，C41 不改。 | P1、P2、T9、C41 |
| Q6 | `ja_only` 是否保留成 Mixed 之後的設定入口？ | 保留：E2／E5 文件化，C13 的 `active=JA` 與 C22 的 `prepare_ja_conversion` 加測試。 | 移除：刪設定與 `in_ja_lane()` 的 `ja_only` 分支，E2／E5／C13／C22 一起改。 | E2、E5、C13、C22 |
| Q7 | 純漢字日文是否要重裝 `ja_lane_grace`？ | 要：C8 加漢字日文判定，C9／C11／C21 的 grace 測試補純漢字案例。 | 不要：C8 保持只看かな／segment，C9／C11／C21 文件化這個限制。 | C8、C9、C11、C21 |

Q1 注意：TSF 讀的是 `reply["info"]["mode_memory"]`，而 `Ready` 沒有 `info`（P3／T4）。所以「engine 送、TSF 讀」之前必須先補協議，不能只加 `as_info()`。

## 9 抽查（20 項對回原始碼）

以下位址在基線 `e486183` 重新讀過，行號與內容一致：

- `lang.rs:8` `pub enum Mode {`；`lang.rs:20` `"mixed" | "en" | "english" => Some(Mode::Mixed)`
- `segment.rs:76-81` `Script::Bopomofo => Lang::Zh`、`Script::Kana => Lang::Ja`、`_ => Lang::Mixed`
- `composition.rs:24-39` `enum Lang { Zh, Ja, Literal }`、`matches!(self, Zh | Ja)`
- `session/mod.rs:875` `in_zh_lane`；`session/mod.rs:883` `in_ja_lane`
- `session/mod.rs:1257-1260` `committed_is_japanese` 的 `detect(ch) == Script::Kana`
- `session/core.rs:509` `if self.ja_lane_grace {`；`core.rs:513` `ch.is_ascii_lowercase()`
- `session/core.rs:648` `if self.mixed_zh_lane_starts(ch) {`；`core.rs:841` `materialize_zh_lane`
- `session/core.rs:2534` `clear_composition`；`core.rs:2540` `self.zh_lane = false`
- `session/units.rs:757` `match segment.lang {`；`units.rs:233` `lang: Lang::En`
- `session/mixed.rs:1201` `try_japanese_run`；`session/mixed.rs:3458` `plan_latin_text`
- `mixed.rs:3207` `fn group_words`；`mixed.rs:3286` `fn resolve_han`；`mixed.rs:3327` `fn merge_atoms`
- `mixed_latin.rs:1054` `pub fn split(...)`；`mixed_latin.rs:440` `fn lang_rank`
- `settings.rs:726` `pub fn japanese(&self) -> bool`；`settings.rs:810` `effective_start_mode`
- `config.rs:220` `ja_only: settings.japanese()`；`config.rs:264` `mode_from_settings`
- `engine/lib.rs:1047` `fn sync_epoch`；`engine/lib.rs:1209` `start_mode: registry.start_mode.clone()`
- `ht-tsf/src/session.rs:1494` `self.shared = reply["info"]["mode_memory"] == "shared"`
- `ht-tsf/src/session.rs:1669` `let start_english = reply["info"]["start_mode"] == "english"`
- `ht-tsf/src/service.rs:2240` `match english_route(english, st.composing, printable, st.navigating)`
- `ht-tsf/src/route.rs:34-54` `english_route` 的四個分支
- `ht-core/src/ja/input.rs:397` `self.push(ch.to_ascii_lowercase())`；`ja/decode.rs:224` `Segment::new(start, end, Lang::Ja, Script::Kana)`

## 10 掃描方法與排除

- 逐檔讀過：`crates/ht-core/src/session/*.rs`、`crates/ht-core/src/ja/*.rs`、`mixed_latin.rs`、`segment.rs`、`lang.rs`、`composition.rs`、`crates/ht-core/src/mixed.rs`、`crates/ht-tsf/src/session.rs`、`service.rs`、`route.rs`。
- 關鍵字：`Lang::`、`Mode`、`ja_only`、`ja_run`、`zh_lane`、`ja_lane`、`is_ascii_lowercase`、`Script::Kana`、`Script::Bopomofo`、`start_mode`、`mode_memory`、`primary_language`、`english`、`japanese`、`zhuyin`、`shared`、`mode_known`。
- 排除：`#[cfg(test)]`、`mod tests`、`*_tests.rs`、註解與文件字串、`ht-cli` 診斷工具、`ht-settings-ui`、平台整合 crate。
- 本次沒有跑 `cargo test` 或 `cargo build`；只做靜態清點。
