# Review Backlog 實作報告（2026-12-14）

Branch `task/review-backlog`，base `main d4fd362`（v0.4.9）。五區 worker 平行實作後
`--no-ff` merge。未 push、未 tag（由主 agent 處理）。
環境限制：無資料根、無 Windows、無簽章 secret、無 GitHub variables 值、無 nextest。

## 逐 ID 狀態

### USER
| ID | 狀態 | 說明 |
|---|---|---|
| USER-1 | DONE | Linux 目錄 0c→hachitype 不遷移；grep '"0c"' 兩檔=0 |
| USER-2 | PARTIAL/BLOCKED | magic HTJADIC+LegacyMagic 錯誤、Rules "hachitype"+退休映射測試 DONE；pack 重建/新 bundle BLOCKED（無 Mozc/資料根）。manifest 識別字（0c-lexicon-manifest/1 等）未改，待 review 確認 |
| USER-3 | PARTIAL/BLOCKED | vars.* 移除、placeholder 常數+fail-closed；實際 URL/SHA 待 USER-2 產出填入，填前資料包 job 刻意全紅 |

### SEC
| ID | 狀態 | 說明 |
|---|---|---|
| SEC-1 | DONE* | FIRST_PIPE_INSTANCE+client 驗 server pid/image/SID/session；*Windows 未 runtime 驗證 |
| SEC-2 | DONE* | 同 SID+session、破壞性 op 需非 AppContainer+integrity≥Medium 或管理權杖；判定邏輯已測，Windows token 取得未編譯驗證 |
| SEC-3 | DONE | MIT-Funmula 原文允許再散布（保留 notice）；NOTICE/legal/installer 一致 |
| SEC-4 | DONE | 損壞隔離備份、NewerFormat 拒寫，測試通過 |
| SEC-5 | DONE | private 不進左文、early return 前更新 |
| SEC-6 | DONE | 深刪所有索引+tombstone；左文聚合 contexts 依既有釘住測試保留 |
| SEC-7 | DONE | 統一 tombstone+learn_guard |
| SEC-8 | DONE | 全形/分隔電話/分段卡號/密碼形狀/URL，表驅動測試 |
| SEC-9 | DONE | private/learning/guard 檢查 |
| SEC-10 | DONE | log 去明文 |
| SEC-11 | DONE* | fail-closed Private、第一鍵不送；Windows host 未實測，行為變化需觀察 |
| SEC-12 | DONE | 旗標每次檢查、刪檔即關 |
| SEC-13 | PARTIAL | 0600/tmp 清理/32MiB/unknown 保留/TSF log DACL；UI 清除匯出、反安裝提示、目錄 ACL 未做 |

### ST
| ID | 狀態 | 說明 |
|---|---|---|
| ST-1 | DONE | mutator 全 bump（idle/flush 戳記例外有註記） |
| ST-2 | DONE | worker 必回覆、spawn 不 panic |
| ST-3 | DONE | style 不清非 zh 組字 |
| ST-4 | PARTIAL | 多數完成；Enter apply 失敗 fall-through 未改、小項靠回歸覆蓋未逐項新測試 |
| ST-5 | DONE | exp(-cost/1000)，3000–8000 測試 |
| ST-6 | DONE | 量測+UNKNOWN 改 MAX-1，構造測試；1151 未跑（無資料） |
| ST-7 | DONE | 量測證明三路徑可相反，屬各自意圖不統一 |
| ST-8 | DONE | manifest 上限/penalty 扣除/無效最低分 |
| ST-9 | DONE | 600 單位 hyps=4757 約 224ms debug；>256 cap k=4 |
| ST-10 | DONE | LM finite/範圍/orphan 驗證 |
| ST-11 | DONE | hint key+proto validate |
| ST-12 | DONE | Hello+token Shutdown，真 serve 整合測試 |
| ST-13 | DONE | panic hook 串接 previous |
| ST-14 | DONE | destroy 確認、裸指標 scoped closure |
| ST-15 | DONE | pipe 名完整 SID+session、override 只 debug；engine/TIP 須同版 |
| ST-16 | DONE | handshake 5s/idle 30min/pre-hello 上限 8 |
| ST-17 | PARTIAL | 多數完成；overlapped 取消有界等 1s 後仍 wait 收尾（防 UAF） |

### DATA
| ID | 狀態 | 說明 |
|---|---|---|
| DATA-1 | PARTIAL/BLOCKED | 同 USER-3 |
| DATA-2 | DONE | SHA 必填、cache hit 重算、合成根實測竄改被擋 |
| DATA-3 | DONE | Startup=Full hash、同大小替換擋、逃生口 HT_ALLOW_UNVERIFIED_DATA |
| DATA-4 | DONE | catalog 15 筆、LM/JA manifest 啟動驗 |
| DATA-5 | DONE* | mmap→read-to-memory（記憶體 +~147MB）、installer ACL；*Windows ACL 未實機 |
| DATA-6 | DONE | env override 驗 hash、weights 順序、download 死碼刪 |
| DATA-7 | DONE | L-28、jadic 不硬編、ledger 白名單、lexmerge 實際 commit/hash |
| DATA-8 | PARTIAL/BLOCKED | PSF-2.0 全文補齊；其餘 7 項 legal 待確認表（owner/期限待指派），未造假 |

### CI
| ID | 狀態 | 說明 |
|---|---|---|
| CI-1 | DONE* | 未簽 publish 失敗、signtool verify、SignedUninstaller；*Windows 未驗 |
| CI-2 | PARTIAL/BLOCKED | action pin SHA 未做（無網路查真 SHA，不編造）、獨立簽章 job 未做；PFX 清理/密碼不進命令列/cache-targets false 已做 |
| CI-3 | DONE | 全 --locked |
| CI-4 | DONE | PR installer/Linux smoke/settings-ui check |
| CI-5 | DONE* | park 9 檔 rollback、降級防護、MinVersion；*未實機 |
| CI-6 | DONE | tarball README 宣告+smoke |
| CI-7 | DONE | 禁 clobber、SBOM、attestation |
| CI-8 | DONE | audit/deny/dependabot/codeql、權限收斂、toolchain 驗、tip-register gate、腳本測試進 CI |

### EVAL
| ID | 狀態 | 說明 |
|---|---|---|
| EVAL-1 | DONE | report_missing、HT_REQUIRE_DATA 時比滿 31 斷言 |
| EVAL-2 | PARTIAL | commit 全比+候選相對順序鎖；逐步全比實測 30/43（前身快照漂移），文件已說明 |
| EVAL-3 | PARTIAL/BLOCKED | splitmix64 重切+分佈測試；bench 數字重跑 BLOCKED（無評測根），舊 74% 標非盲測 |
| EVAL-4 | DONE | 數字標題庫/平台/調參集 |
| EVAL-5 | DONE | README 路徑佔位+資料包說明 |
| EVAL-6 | PARTIAL | release 斷言確認+文件；release CI job 未新增 |

### PERF
| ID | 狀態 | 說明 |
|---|---|---|
| PERF-1 | PARTIAL | CandidateState 型別+不變量測試；Session 231 處欄位未搬（與 A 重疊） |
| PERF-2 | DONE | 刪無呼叫 dead 方法/型別，其餘文件標契約面 |
| PERF-3 | DONE | ht-platform 只剩 panic_hook、文件改事實 |
| PERF-4 | DONE | diversity 真快取、排序預算、clone 減、LM 表 OnceLock、羅馬字 Arc、CandidateSet HashSet；合成量測見 E 區報告 |
| PERF-5 | DONE | 快取鍵補齊 |
| PERF-6 | DONE | 刪忽略欄位、NaN 修、量級測試鎖定 |
| PERF-7 | PARTIAL | SAFETY 註解 ht-engine 全覆蓋+clippy warn、let _ log、String 錯誤改 thiserror、logging.md；tsf.log 歸 B 已處理旗標，競態未全解 |

### DOC
| ID | 狀態 | 說明 |
|---|---|---|
| DOC-1 | DONE | status 0.4.9 |
| DOC-2 | DONE | proto v7 |
| DOC-3 | DONE | golden 43 |
| DOC-4 | DONE | crate-layout/RETIRED 26/settle-eval/路徑佔位/歷史標記 |
| DOC-5 | DONE | CONTRIBUTING/SECURITY/issue template（根目錄+.github 兩份，待去重） |
| DOC-6 | DONE* | 資料頁全角色、移除 disabled 按鈕、--help 可見、尺寸記憶、a11y；*Windows GUI 未實機、settings-ui 測試本機缺 libxkbcommon 未執行 |
| DOC-7 | PARTIAL | accessible name+DPI+UIElement+register rollback+secure mode（installer 已同步）+deadline+spawn 清 env+hotkey 上限；完整 UIA provider 未做 |
| DOC-8 | PARTIAL | 未用依賴刪 3（含 ht-tsf serde，整合時補）、expect 訊息；trait 改名/wide 收斂未做 |

### KEEP
KEEP-1..5 全部 untouched（AGENTS 流程、env 逃生口保留只補驗證、無 telemetry、
bundle 不進 git、holdout 歷史文件標明）。

## 整合驗證證據
- cargo check --workspace --exclude ht-settings-ui：通過（整合衝突 5 處已解，
  含 diversity RefCell 語意衝突）
- cargo check -p ht-settings-ui：通過（5m41s）
- cargo fmt --all -- --check：OK；scripts/check-brand.py：乾淨
- cargo test --locked -j2：ht-core lib 1297 passed/2 ignored、ht-data 99、
  ht-platform 3、ht-proto 49、ht-settings 93、ht-transport 23、
  ht-cli lib 102、ht-engine lib 120、ht-tsf lib 221，0 failed
- 各區 worker 定向測試見其 commit（A: ht-core 1290、engine 全整合；
  B: transport/proto/engine/tsf；C: ht-data 99、YAML/bash/py 檢查、合成資料根；
  D: settings 93、zh-golden 43/43、brand 乾淨；E: core 相關 filter 全過）
- 未跑：workspace 全量 nextest（未安裝）、Windows target 編譯、資料根 eval/bench、
  installer ISCC/簽章、settings-ui 執行測試（缺 libxkbcommon-x11）

## Commits（main..HEAD）
見 git log：五區各一 commit + 五個 merge commit + 本報告 commit。

## 已知風險（行為變化，review 重點）
1. **資料包不相容**：pack magic 改 HTJADIC，舊 pack 直接拒絕，必須重建 bundle
   並填 USER-3 placeholder，否則 CI 資料 job 全紅、使用者無法啟動日文。
2. **pipe 名改版**：engine/TIP/supervisor 必須同版，舊 supervisor 遷移路徑未實機驗。
3. **privacy fail-closed**：不確定宿主第一鍵 passthrough，需 Word/Outlook/遊戲實測。
4. **啟動驗 hash**：資料被改/缺 manifest 拒絕啟動（逃生口 HT_ALLOW_UNVERIFIED_DATA）；
   read-to-memory 記憶體 +~147MB，啟動多讀全檔 hash。
5. **未簽章 publish 失敗**：簽章 secret 未設定前無法發版（刻意 fail-closed）。
6. **forget/tombstone 行為**：ja 手選 forget 後被擋、learn_guard 收緊可能少學。
7. **Linux 設定目錄改名不遷移**：既有 Linux 使用者設定重置（使用者拍板）。
8. **holdout 重切**：舊數字不可比，bench 需在資料根重跑。
9. Windows-only 程式（auth token、FIRST_PIPE_INSTANCE、ACL、DPI、register rollback、
   settings-ui MessageBox）僅靜態審查，API 簽名需 Windows CI/實機確認。
10. DOC-5 有根目錄與 .github 兩份 CONTRIBUTING/SECURITY，建議去重留一份。
