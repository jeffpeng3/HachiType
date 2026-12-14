; HachiType 的 Inno Setup 安裝腳本。
;
; # 怎麼建
;
;     .\installer\build.ps1 -DataRoot <資料根目錄>
;
; 建置腳本會先 cargo build、暫存 payload、跑 check-payload.py、簽章，最後叫
; ISCC 編這個檔。版本號由腳本用 /DMyAppVersion= 與 /DIsoVersion= 傳進來；
; 直接開 Inno Setup IDE 按編譯會用到下面的預設值，不要那樣發版。
;
; # 為什麼是 Inno 而不是 MSI
;
; TSF DLL 被 explorer 等宿主以 image section 載入，MSI 的 InstallFiles 直接
; 覆寫會失敗，Restart Manager 又會嘗試關閉宿主。Inno 可以關掉 Restart Manager，
; 並在檔案複製前用 PrepareToInstall 把舊檔讓開。
;
; # 授權
;
; PrepareToInstall／SweepLeftovers／CurUninstallStepChanged 的「先刪、刪不掉
; 改名 .old-<時間戳>、再不行排開機刪除」做法參考 Zosuya/Tsunagi-IME
; （GPL-3.0-or-later）。這裡是照同樣策略重寫的 ht 版本，沒有逐行複製；
; ht 是 AGPL-3.0-only，GPLv3 與 AGPLv3 相容。
;
; # 升級時不能改的東西
;
; AppId 一旦發布就不能改。Windows 靠它認出「同一個程式的新版本」；改了會變成
; 兩個項目並存，舊版還會留在「應用程式與功能」裡。

#define MyAppName "HachiType"
#define MyAppPublisher "hachitype"
#define MyAppURL "https://github.com/jeffpeng3/hachitype"

; 顯示版本與檔名用完整字串（可含 -rc.1）；VersionInfoVersion 只吃四段數字。
#ifndef MyAppVersion
  #define MyAppVersion "0.1.0"
#endif
#ifndef IsoVersion
  #define IsoVersion "0.1.0.0"
#endif
#ifndef PayloadDir
  #define PayloadDir "..\target\installer\payload"
#endif
#define Root ".."

[Setup]
; 固定 AppId：安裝項目判斷全靠它。這個值與舊 MSI 的 UpgradeCode 無關。
AppId={{EF7AD1D4-1BA4-41AE-AD3A-768BEA4D64B4}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}/issues
AppUpdatesURL={#MyAppURL}/releases
VersionInfoVersion={#IsoVersion}

; 與現行 C:\Program Files\hachitype 一致。
DefaultDirName={autopf}\hachitype
; 使用者按「瀏覽」選到既有目錄時，不要再接一層 AppName。
AppendDefaultDirName=no
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
LicenseFile={#Root}\LICENSE
OutputDir={#Root}\target\installer
OutputBaseFilename=hachitype-{#MyAppVersion}-x64-setup
UninstallDisplayIcon={app}\ht-settings-ui.exe
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
SetupLogging=yes

; TSF 註冊寫 HKLM、安裝到 Program Files、排程開機刪除，三件都需要管理員。
PrivilegesRequired=admin
; 最低 Windows 10（TSF／GPUI 需求）；更舊系統直接拒絕，不裝半套。
MinVersion=10.0.10240
#ifdef SignUninstaller
; uninstaller 簽章：build.ps1 用 /DSignUninstaller 與 /Shtsign=<signtool 指令>
; 傳入（只帶 thumbprint，不帶 PFX／密碼）。未簽章建置不定義此旗標。
SignedUninstaller=yes
SignTool=htsign
#endif
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible

; 關掉 Restart Manager。Inno 預設會偵測占用檔案的程式並嘗試關閉；對輸入法
; 而言，占用 ht-tsf.dll 的通常是 explorer，關掉等於桌面消失，而且它會立刻
; 重啟又載回 DLL。檔案讓路改由 [Code] 的 PrepareToInstall 處理。
CloseApplications=no
RestartApplications=no

[Languages]
Name: "zh"; MessagesFile: "languages\ChineseTraditional.isl"
Name: "en"; MessagesFile: "compiler:Default.isl"

[CustomMessages]
zh.EnableIme=安裝後把 HachiType 加入輸入法清單
en.EnableIme=Add HachiType to the input method list
zh.RunSmoke=安裝後執行診斷（會花幾秒；結果寫到 %LOCALAPPDATA%\hachitype\doctor）
en.RunSmoke=Run diagnostics after installation (takes a few seconds; results go to %LOCALAPPDATA%\hachitype\doctor)
zh.MsgRegistering=正在向系統註冊輸入法…
en.MsgRegistering=Registering the input method...
zh.MsgEnabling=正在把 HachiType 加入輸入法清單…
en.MsgEnabling=Adding HachiType to the input method list...
zh.OpenSettings=開啟 HachiType 設定
en.OpenSettings=Open HachiType settings
zh.ErrLocked=無法更新 HachiType：舊的程式檔正在使用中，而且無法讓路。請重新開機後再安裝一次。
en.ErrLocked=Cannot update HachiType: an old program file is in use and could not be moved aside. Please restart Windows and run the installer again.
zh.ErrEngineRunning=無法停止正在執行的 HachiType 引擎，檔案可能還是舊版。請關閉所有使用 HachiType 的程式，或重新開機後再安裝一次。
zh.ErrDowngrade=已安裝的 HachiType 版本比這個安裝程式新，拒絕降級。如需降級請先反安裝，或以 /AllowDowngrade=1 執行。
en.ErrDowngrade=A newer HachiType is already installed; downgrade refused. Uninstall first, or run with /AllowDowngrade=1.
en.ErrEngineRunning=Cannot stop the running HachiType engine, so the new files may not take effect. Close all programs using HachiType, or restart Windows and run the installer again.

[Tasks]
Name: "enableime"; Description: "{cm:EnableIme}"
; 安裝後診斷預設不跑：它只是疑難排解紀錄，不影響能否打字。使用者要的話
; 自己勾；靜默安裝（/VERYSILENT）也維持不跑。
Name: "smoke"; Description: "{cm:RunSmoke}"; Flags: unchecked

[Dirs]
; ProgramData 資料目錄 ACL：管理員／SYSTEM 可寫，一般使用者唯讀＋執行。
; 資料檔以整份讀入記憶體方式載入（不用 mmap），但唯讀 ACL 仍是防線：
; 同機其他使用者不能替換詞典／模型繞過 manifest hash 驗證的信任根。
; 子目錄繼承此 ACL；{app} 同理收緊。
Name: "{commonappdata}\hachitype"; Permissions: admins-full system-full users-readexec
Name: "{commonappdata}\hachitype\data"; Permissions: admins-full system-full users-readexec
Name: "{app}"; Permissions: admins-full system-full users-readexec

[Files]
; 升級／反安裝前用來優雅停止舊引擎。這份不進 {app}，只由 [Code] 的
; ExtractTemporaryFile 解到 {tmp} 執行；`--stop` 會先要求舊監督者收尾，
; 真的不回應才送 Shutdown 存檔後強制結束。檔名加 -stop 是為了讓 log 與
; 工作管理員看得出這是安裝器帶起來的輔助行程。
;
; 放在 [Files] 最前面：SolidCompression=yes 時，ExtractTemporaryFile 要先把
; 前面的檔案解到記憶體；它又是 PrepareToInstall 最早用到的檔案。
Source: "{#PayloadDir}\ht-engine.exe"; DestDir: "{tmp}"; DestName: "ht-engine-stop.exe"; Flags: dontcopy

; 程式。32 位元 DLL 與 x64 DLL 放在同一層，檔名分架構；CLSID 的機碼檢視由
; 下面 [Registry] 的 HKLM64／HKLM32 決定。ignoreversion：版本升級由 AppId／
; VersionInfoVersion 與 PrepareToInstall 讓路處理，不靠檔案版本比對。
Source: "{#PayloadDir}\ht-tsf.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\ht-tsf-x86.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\ht-engine.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\ht-engine-launcher.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\ht-cli.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\ht-settings-ui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\ht-tsf-smoke.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\ht-tip-register.exe"; DestDir: "{app}"; Flags: ignoreversion
; 安裝後診斷；只有勾選 smoke 工作時，下面的 [Run] 才以原使用者身分執行，
; log 寫到該使用者的 %LOCALAPPDATA%\hachitype\doctor。
Source: "{#PayloadDir}\post-install-doctor.ps1"; DestDir: "{app}"; Flags: ignoreversion

; 授權文件：payload 內的路徑與 repo 相同，check-payload.py 直接比對雜湊。
Source: "{#PayloadDir}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\NOTICE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\legal\THIRD-PARTY-NOTICES.md"; DestDir: "{app}\legal"; Flags: ignoreversion
Source: "{#PayloadDir}\legal\RUST-THIRD-PARTY-NOTICES.md"; DestDir: "{app}\legal"; Flags: ignoreversion
Source: "{#PayloadDir}\legal\licenses\README.md"; DestDir: "{app}\legal\licenses"; Flags: ignoreversion
Source: "{#PayloadDir}\legal\licenses\Apache-2.0.txt"; DestDir: "{app}\legal\licenses"; Flags: ignoreversion
Source: "{#PayloadDir}\legal\licenses\CC-BY-4.0.txt"; DestDir: "{app}\legal\licenses"; Flags: ignoreversion
Source: "{#PayloadDir}\legal\licenses\CC-BY-SA-3.0.txt"; DestDir: "{app}\legal\licenses"; Flags: ignoreversion
Source: "{#PayloadDir}\legal\licenses\CC-BY-SA-4.0.txt"; DestDir: "{app}\legal\licenses"; Flags: ignoreversion
Source: "{#PayloadDir}\legal\licenses\ENGLISH-DATA-NOTICE.txt"; DestDir: "{app}\legal\licenses"; Flags: ignoreversion
Source: "{#PayloadDir}\legal\licenses\ESDB-SCOWL-LICENSE.txt"; DestDir: "{app}\legal\licenses"; Flags: ignoreversion
Source: "{#PayloadDir}\legal\licenses\IPADIC-COPYING.txt"; DestDir: "{app}\legal\licenses"; Flags: ignoreversion
Source: "{#PayloadDir}\legal\licenses\MIT.txt"; DestDir: "{app}\legal\licenses"; Flags: ignoreversion
Source: "{#PayloadDir}\legal\licenses\MIT-Funmula.txt"; DestDir: "{app}\legal\licenses"; Flags: ignoreversion
Source: "{#PayloadDir}\legal\licenses\PSF-2.0.txt"; DestDir: "{app}\legal\licenses"; Flags: ignoreversion
Source: "{#PayloadDir}\legal\licenses\Mozc-LICENSE.txt"; DestDir: "{app}\legal\licenses"; Flags: ignoreversion
Source: "{#PayloadDir}\legal\licenses\Mozc-README.txt"; DestDir: "{app}\legal\licenses"; Flags: ignoreversion
Source: "{#PayloadDir}\legal\licenses\name-suggestion-index-BSD-3-Clause.txt"; DestDir: "{app}\legal\licenses"; Flags: ignoreversion
Source: "{#PayloadDir}\legal\licenses\UNIDIC-AUTHORS.md"; DestDir: "{app}\legal\licenses"; Flags: ignoreversion
Source: "{#PayloadDir}\legal\licenses\UNIDIC-BSD-2025.12-artifact.txt"; DestDir: "{app}\legal\licenses"; Flags: ignoreversion
Source: "{#PayloadDir}\legal\licenses\UNIDIC-BSD-consortium.txt"; DestDir: "{app}\legal\licenses"; Flags: ignoreversion
Source: "{#PayloadDir}\legal\licenses\UNIDIC-COPYING.txt"; DestDir: "{app}\legal\licenses"; Flags: ignoreversion
Source: "{#PayloadDir}\legal\licenses\ZH-DATA-NOTICE.txt"; DestDir: "{app}\legal\licenses"; Flags: ignoreversion

; 資料：清單來自資料根目錄 manifest.json 的 shipped: true。安裝到共用位置，
; 引擎以 mmap 讀取；setup 不碰使用者自己的 %LOCALAPPDATA%\hachitype。
; BEGIN GENERATED DATA FILES
; 由 installer/gen_files.py 從 data/manifest.json 產生，勿手改。
Source: "{#PayloadDir}\data\manifest.json"; DestDir: "{commonappdata}\hachitype\data"; Flags: ignoreversion
Source: "{#PayloadDir}\data\packs\ja-lexicon-mozc-v2.pack"; DestDir: "{commonappdata}\hachitype\data\packs"; Flags: ignoreversion
Source: "{#PayloadDir}\data\packs\ja-lexicon-mozc-v2.manifest.json"; DestDir: "{commonappdata}\hachitype\data\packs"; Flags: ignoreversion
Source: "{#PayloadDir}\data\build-zh\lexicon.bin"; DestDir: "{commonappdata}\hachitype\data\build-zh"; Flags: ignoreversion
Source: "{#PayloadDir}\data\build-zh-bigram\lm.bin"; DestDir: "{commonappdata}\hachitype\data\build-zh-bigram"; Flags: ignoreversion
Source: "{#PayloadDir}\data\build-zh-bigram\manifest.json"; DestDir: "{commonappdata}\hachitype\data\build-zh-bigram"; Flags: ignoreversion
Source: "{#PayloadDir}\data\build-zh\manifest.json"; DestDir: "{commonappdata}\hachitype\data\build-zh"; Flags: ignoreversion
Source: "{#PayloadDir}\data\english\words.bin"; DestDir: "{commonappdata}\hachitype\data\english"; Flags: ignoreversion
Source: "{#PayloadDir}\data\english\manifest.json"; DestDir: "{commonappdata}\hachitype\data\english"; Flags: ignoreversion
Source: "{#PayloadDir}\data\english\NOTICE.txt"; DestDir: "{commonappdata}\hachitype\data\english"; Flags: ignoreversion
Source: "{#PayloadDir}\data\models\external\jinen-v2-small\jinen-v2-small-Q4_K_M.gguf"; DestDir: "{commonappdata}\hachitype\data\models\external\jinen-v2-small"; Flags: ignoreversion
Source: "{#PayloadDir}\data\models\quant\jinen-v2-xsmall\tokenizer.json"; DestDir: "{commonappdata}\hachitype\data\models\quant\jinen-v2-xsmall"; Flags: ignoreversion
Source: "{#PayloadDir}\data\models\manifest.json"; DestDir: "{commonappdata}\hachitype\data\models"; Flags: ignoreversion
Source: "{#PayloadDir}\data\models\zh-select\manifest.json"; DestDir: "{commonappdata}\hachitype\data\models\zh-select"; Flags: ignoreversion
Source: "{#PayloadDir}\data\models\zh-select\vocab.json"; DestDir: "{commonappdata}\hachitype\data\models\zh-select"; Flags: ignoreversion
Source: "{#PayloadDir}\data\models\zh-select\model.q8_0.gguf"; DestDir: "{commonappdata}\hachitype\data\models\zh-select"; Flags: ignoreversion
; END GENERATED DATA FILES

[Icons]
Name: "{group}\HachiType 設定"; Filename: "{app}\ht-settings-ui.exe"; WorkingDir: "{app}"
Name: "{group}\HachiType 授權"; Filename: "{app}\ht-tip-register.exe"; Parameters: "legal"; WorkingDir: "{app}"

[Registry]
; CLSID 的兩個機碼檢視。TSF 依宿主位元數挑選：64 位元行程讀 64 位元檢視，
; 32 位元行程讀 32 位元檢視（實體位置是 Wow6432Node）。兩份共用同一個 CLSID，
; 使用者的語言清單只有一項。
;
; 檢視用 Root 的 HKLM64／HKLM32 指定，不要用 Flags。Inno 的 [Registry] 從
; 來沒有 32bit／64bit 旗標，任何版本都沒有；那是 [Files]／[Run] 用來指定
; 「這個檔案／行程是 32 位元」的旗標，名字一樣但意義不同。
; HKLM\Software\Classes 就是 HKCR 的機器層級來源，效果與寫 HKCR 相同。
; PipePrefix 是 ht 自己的值，啟動器靠它知道要連 hachitype-<rid> 的 pipe。
Root: HKLM64; Subkey: "Software\Classes\CLSID\{{2F6B41D8-9E07-4C3A-B5F1-8D2C6A9E0473}\InprocServer32"; ValueType: string; ValueName: ""; ValueData: "{app}\ht-tsf.dll"; Flags: uninsdeletekey
Root: HKLM64; Subkey: "Software\Classes\CLSID\{{2F6B41D8-9E07-4C3A-B5F1-8D2C6A9E0473}\InprocServer32"; ValueType: string; ValueName: "ThreadingModel"; ValueData: "Apartment"
Root: HKLM64; Subkey: "Software\Classes\CLSID\{{2F6B41D8-9E07-4C3A-B5F1-8D2C6A9E0473}"; ValueType: string; ValueName: "PipePrefix"; ValueData: "hachitype"; Flags: uninsdeletekey

Root: HKLM32; Subkey: "Software\Classes\CLSID\{{2F6B41D8-9E07-4C3A-B5F1-8D2C6A9E0473}\InprocServer32"; ValueType: string; ValueName: ""; ValueData: "{app}\ht-tsf-x86.dll"; Flags: uninsdeletekey
Root: HKLM32; Subkey: "Software\Classes\CLSID\{{2F6B41D8-9E07-4C3A-B5F1-8D2C6A9E0473}\InprocServer32"; ValueType: string; ValueName: "ThreadingModel"; ValueData: "Apartment"
Root: HKLM32; Subkey: "Software\Classes\CLSID\{{2F6B41D8-9E07-4C3A-B5F1-8D2C6A9E0473}"; ValueType: string; ValueName: "PipePrefix"; ValueData: "hachitype"; Flags: uninsdeletekey

; 引擎登入自動啟動。REG_EXPAND_SZ 讓 %LOCALAPPDATA% 在每位使用者登入時各自展開。
; 必須用 --supervise；直接伺服模式沒給 socket 會退回 stdio，TIP 連不上。
; 呼叫 windows subsystem 的 ht-engine-launcher.exe，由它用 CREATE_NO_WINDOW
; 啟動 ht-engine.exe。ht-engine 本身是 console subsystem，Run 直接指它會在
; 登入時開一個終端機視窗，關掉視窗等於殺掉引擎。
; 升級時先刪舊值再寫新值，避免新舊兩條登入命令同時存在、各帶起一份引擎。
; pipe 名由 ht_transport::resolve_pipe_name() 決定，TIP 與引擎都呼叫同一函式，
; 所以 autostart 絕對不能帶 --socket（帶了反而和 TIP 腳踏）。
; --personal-dir 必須指向使用者目錄：資料根目錄是 ProgramData，寫入會失敗。
Root: HKLM; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "hachitype-engine"
Root: HKLM; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: expandsz; ValueName: "hachitype-engine"; ValueData: """{app}\ht-engine-launcher.exe"" --supervise --data ""{commonappdata}\hachitype\data"" --settings ""%LOCALAPPDATA%\hachitype\settings.json"" --personal-dir ""%LOCALAPPDATA%\hachitype"" --personal-prefix personal"; Flags: uninsdeletevalue

[Run]
; 機器層級註冊（HKLM\SOFTWARE\Microsoft\CTF）。安裝程式已提權，直接跑。
Filename: "{app}\ht-tip-register.exe"; Parameters: "machine-register"; StatusMsg: "{cm:MsgRegistering}"; Flags: runhidden waituntilterminated

; 使用者層級啟用。runasoriginaluser 不能省：安裝程式是管理員身分，直接跑會
; 寫到 Administrator 的語言清單，對實際使用者沒有作用。
;
; [Run] 沒有 ignoreerrors 這個旗標（任何版本都沒有），所以這兩步失敗會讓安裝
; 失敗。這是刻意的：使用者清單沒加進去，裝完也不能打字，靜靜成功只會讓問題
; 延後到使用者身上。真的需要「失敗也繼續」，得改用 [Code] 的 Exec／
; ExecAsOriginalUser 自己處理結束碼。
Filename: "{app}\ht-tip-register.exe"; Parameters: "user-install"; Tasks: enableime; StatusMsg: "{cm:MsgEnabling}"; Flags: runhidden waituntilterminated runasoriginaluser

; 裝完就喚起引擎，不等下次登入。
; 走啟動器，和登入自動啟動同一條路徑；runhidden 留著，就算啟動器未來改成
; 有 console 的版本也不會閃視窗。
; 啟動器只負責 CreateProcess，會立刻結束；等待它才能確保下面的驗證不會
; 早於「新引擎被帶起來」。
Filename: "{app}\ht-engine-launcher.exe"; Parameters: "--supervise --data ""{commonappdata}\hachitype\data"" --settings ""{%LOCALAPPDATA}\hachitype\settings.json"" --personal-dir ""{%LOCALAPPDATA}\hachitype"" --personal-prefix personal"; Tasks: enableime; Flags: runhidden waituntilterminated runasoriginaluser

; 驗證執行中的引擎就是剛安裝的這顆 binary（版本＋SHA-256），不只確認
; 「單例鎖有人在」。
; 舊版引擎不理會停止事件，新引擎接手時會先送 Shutdown 存檔再強制結束；
; 這一步把接手結果變成安裝時就看得到的失敗，不會拖到下次登入。
Filename: "{app}\ht-engine.exe"; Parameters: "--verify-running"; Tasks: enableime; Flags: runhidden waituntilterminated runasoriginaluser

; 安裝完成後跑一次 doctor；預設不跑，要使用者在 [Tasks] 勾選 smoke 才會執行。
; runasoriginaluser 不能省：診斷要讀原使用者的
; 語言清單與 TSF 啟用狀態，log 與剪貼簿也必須落在原使用者的
; %LOCALAPPDATA%。
;
; -NoUi 不能省：GitHub runner 是互動工作階段，doctor 只要有 FAIL 就會跳
; MessageBox；[Run] 的 waituntilterminated 會永遠等不到關閉，安裝就卡住
; （run 45624582847）。安裝期只負責留下紀錄，結果由 install-smoke 的
; 「安裝後 doctor」以 -NoUi -ExitWithSmokeCode 斷言。
Filename: "powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File ""{app}\post-install-doctor.ps1"" -NoUi"; Tasks: smoke; Flags: runhidden waituntilterminated runasoriginaluser

Filename: "{app}\ht-settings-ui.exe"; Description: "{cm:OpenSettings}"; Flags: postinstall nowait skipifsilent unchecked

[UninstallRun]
; 先停引擎與啟動器。`--stop` 走和升級同一條路徑：先要求監督者優雅收尾，
; 不回應就送 Shutdown 存檔後強制結束；`[Code]` 的 usUninstall 還會再確認一次，
; 避免反安裝刪檔時還握著 ht-engine.exe。
Filename: "{app}\ht-engine.exe"; Parameters: "--stop"; Flags: runhidden waituntilterminated; RunOnceId: "StopEngine"

; 再做 machine-unregister。user-uninstall 需要原使用者身分，但 [UninstallRun]
; 不支援 runasoriginaluser；profile 移除後語言清單的項目自然失效。
Filename: "{app}\ht-tip-register.exe"; Parameters: "machine-unregister"; Flags: runhidden waituntilterminated; RunOnceId: "UnregisterTip"

[UninstallDelete]
Type: files; Name: "{app}\*.old-*"
Type: files; Name: "{app}\*.rollback-*"
; 安裝後診斷的 log 與 last.txt；反安裝不需要這支腳本留下的紀錄。
Type: filesandordirs; Name: "{localappdata}\hachitype\doctor"

[Code]
const
  MOVEFILE_DELAY_UNTIL_REBOOT = $4;

var
  GScheduledDelete: Boolean;
  GParkedFiles: TArrayOfString;
  GParkedOriginals: TArrayOfString;
  GInstallSucceeded: Boolean;

// 第二個參數宣告成 Cardinal 才傳得了 NULL；傳 0 才是「刪除」，空字串不是 NULL。
function MoveFileExDelete(lpExistingFileName: String; lpNewFileName: Cardinal;
  dwFlags: Cardinal): Boolean;
  external 'MoveFileExW@kernel32.dll stdcall';

// 能刪就刪；刪不掉（DLL 被載入時是 image section）就登記下次開機刪。
procedure DeleteOrScheduleDelete(const Path: String);
begin
  if not FileExists(Path) then
    Exit;
  if DeleteFile(Path) then
    Log('已刪除：' + Path)
  else if MoveFileExDelete(Path, 0, MOVEFILE_DELAY_UNTIL_REBOOT) then begin
    GScheduledDelete := True;
    Log('刪不掉，已登記下次開機刪除：' + Path);
  end
  else
    Log('刪不掉，登記開機刪除也失敗：' + Path);
end;

// 清掉先前讓路留下的 .old-*。時間戳命名讓每一輪都能改名，不會被上一輪的
// 殘骸卡住；殘骸仍被占用時就排開機刪除。
procedure SweepOneLeftover(const Dir, BaseName: String);
var
  R: TFindRec;
begin
  if FindFirst(Dir + '\' + BaseName + '.old-*', R) then begin
    try
      repeat
        DeleteOrScheduleDelete(Dir + '\' + R.Name);
      until not FindNext(R);
    finally
      FindClose(R);
    end;
  end;
end;

function ProgramFileCount: Integer;
begin
  Result := 9;
end;

function ProgramFileName(const Index: Integer): String;
begin
  case Index of
    0: Result := 'ht-tsf.dll';
    1: Result := 'ht-tsf-x86.dll';
    2: Result := 'ht-engine.exe';
    3: Result := 'ht-engine-launcher.exe';
    4: Result := 'ht-cli.exe';
    5: Result := 'ht-settings-ui.exe';
    6: Result := 'ht-tsf-smoke.exe';
    7: Result := 'ht-tip-register.exe';
  else
    Result := 'post-install-doctor.ps1';
  end;
end;

procedure SweepLeftovers(const Dir: String);
var
  I: Integer;
begin
  for I := 0 to ProgramFileCount - 1 do begin
    SweepOneLeftover(Dir, ProgramFileName(I));
    // 上次安裝中斷留下的 rollback 檔：新一輪安裝前清掉（引擎已停）。
    SweepOneLeftover(Dir, ProgramFileName(I) + '.rollback');
  end;
end;

// 全部程式檔先 park 成 .rollback-<時間戳>（不直接刪除）：安裝成功才刪
// park 檔，失敗（PrepareToInstall 後段、檔案複製、[Run]）由
// RestoreParkedFiles 把舊版原樣還原，避免半套狀態。
function ParkFile(const Path: String): String;
var
  Stamp: String;
  N: Integer;
begin
  Result := '';
  if not FileExists(Path) then
    Exit;
  Stamp := Path + '.rollback-' + GetDateTimeString('yyyymmddhhnnss', #0, #0);
  if RenameFile(Path, Stamp) then begin
    N := GetArrayLength(GParkedFiles);
    SetArrayLength(GParkedFiles, N + 1);
    SetArrayLength(GParkedOriginals, N + 1);
    GParkedFiles[N] := Stamp;
    GParkedOriginals[N] := Path;
    Log('舊檔已 park 供 rollback：' + Stamp);
  end
  else
    Result := ExpandConstant('{cm:ErrLocked}') + #13#10 + Path;
end;

procedure RestoreParkedFiles;
var
  I: Integer;
begin
  for I := 0 to GetArrayLength(GParkedFiles) - 1 do begin
    if FileExists(GParkedOriginals[I]) then
      DeleteFile(GParkedOriginals[I]);
    if RenameFile(GParkedFiles[I], GParkedOriginals[I]) then
      Log('rollback 還原：' + GParkedOriginals[I])
    else
      Log('rollback 還原失敗（park 檔保留）：' + GParkedFiles[I]);
  end;
  SetArrayLength(GParkedFiles, 0);
  SetArrayLength(GParkedOriginals, 0);
end;

procedure DeleteParkedFiles;
var
  I: Integer;
begin
  for I := 0 to GetArrayLength(GParkedFiles) - 1 do
    DeleteOrScheduleDelete(GParkedFiles[I]);
  SetArrayLength(GParkedFiles, 0);
  SetArrayLength(GParkedOriginals, 0);
end;

function ParkProtectedFiles(const Dir: String): String;
var
  I: Integer;
begin
  Result := '';
  for I := 0 to ProgramFileCount - 1 do begin
    Result := ParkFile(Dir + '\' + ProgramFileName(I));
    if Result <> '' then begin
      RestoreParkedFiles;
      Exit;
    end;
  end;
end;

// 用 tasklist 的輸出確認引擎行程。PowerShell 不可用時的備援。
//
// tasklist 沒有 session 過濾，這個備援是 machine-wide：其他登入使用者的
// 引擎會讓結果變成「可能還在跑」。這是刻意的 fail-closed，呼叫端會停下
// 安裝而不是冒險覆蓋檔案。
//
// 回傳 False 只代表 tasklist 明確列出「沒有這組 ht 行程」；工具本身失敗時
// 呼叫端仍要當成「可能還在跑」。清單要和 PowerShell 路徑一致：
// engine、launcher、settings-ui、smoke。
function TasklistShowsEngine(var Known: Boolean): Boolean;
var
  Code, I: Integer;
  TempFile: String;
  Lines: TArrayOfString;
  Lower: String;
begin
  Result := False;
  Known := False;
  TempFile := ExpandConstant('{tmp}\ht-engine-processes.txt');
  DeleteFile(TempFile);
  if not Exec(ExpandConstant('{cmd}'),
      '/C tasklist /NH /FO CSV > "' + TempFile + '" 2>NUL',
      '', SW_HIDE, ewWaitUntilTerminated, Code) then begin
    Log('tasklist 執行失敗，無法確認 ht 相關行程（engine／launcher／settings-ui／smoke）');
    Exit;
  end;
  if Code <> 0 then begin
    Log(Format('tasklist 結束碼 %d，無法確認 ht 相關行程（engine／launcher／settings-ui／smoke）', [Code]));
    Exit;
  end;
  if not FileExists(TempFile) then begin
    Log('tasklist 沒有產生輸出，無法確認 ht 相關行程（engine／launcher／settings-ui／smoke）');
    Exit;
  end;
  if not LoadStringsFromFile(TempFile, Lines) then begin
    Log('讀取 tasklist 輸出失敗，無法確認 ht 相關行程（engine／launcher／settings-ui／smoke）');
    Exit;
  end;
  Known := True;
  for I := 0 to GetArrayLength(Lines) - 1 do begin
    Lower := Lowercase(Lines[I]);
    if (Pos('ht-engine.exe', Lower) > 0) or
        (Pos('ht-engine-launcher.exe', Lower) > 0) or
        (Pos('ht-settings-ui.exe', Lower) > 0) or
        (Pos('ht-tsf-smoke.exe', Lower) > 0) then begin
      Result := True;
      Exit;
    end;
  end;
end;

// ht 自家行程（引擎／啟動器／設定 UI／smoke）是否還在執行。
//
// 確認工具本身壞掉時要保守回 True（可能還在跑），不能把「不知道」當成
// 「沒有在跑」而繼續覆蓋檔案。呼叫端會因此停下安裝，讓使用者看到訊息。
function EngineProcessesRunning: Boolean;
var
  Code: Integer;
  Known: Boolean;
begin
  Result := True;
  // 只檢查目前 session：提權安裝器不該因為其他登入使用者有引擎而停下。
  // -ErrorAction Stop：權限或 CIM 錯誤要讓 PowerShell 回非 0，不能靜默
  // 當成「找不到行程」。ObjectNotFound 才是真的沒有這個名稱。
  if Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
      '-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -Command ' +
      '"$ErrorActionPreference=''Stop''; ' +
      '$s=[System.Diagnostics.Process]::GetCurrentProcess().SessionId; ' +
      '$found=$false; ' +
      'foreach ($n in @(''ht-engine'',''ht-engine-launcher'',''ht-settings-ui'',''ht-tsf-smoke'')) { ' +
      'try { $p=Get-Process -Name $n -ErrorAction Stop } ' +
      'catch { if ($_.CategoryInfo.Category -eq ''ObjectNotFound'') { continue }; exit 2 }; ' +
      'if ($p | Where-Object { $_.SessionId -eq $s }) { $found=$true } }; ' +
      'if ($found) { exit 1 } else { exit 0 }"',
      '', SW_HIDE, ewWaitUntilTerminated, Code) then begin
    if Code = 2 then
      Log('PowerShell 無法確認 ht 相關行程（engine／launcher／settings-ui／smoke，權限或 CIM 錯誤），保守視為仍在執行');
    Result := Code <> 0;
    Exit;
  end;
  Log('PowerShell 無法執行；改用 tasklist 確認引擎行程（machine-wide、fail-closed）');
  Result := TasklistShowsEngine(Known);
  if not Known then begin
    Result := True;
    Log('無法確認 ht 相關行程（engine／launcher／settings-ui／smoke）是否結束，保守視為仍在執行');
  end;
end;

// 用指定版本的 ht-engine 執行 --stop。安裝時傳 {tmp} 的新版（舊版引擎不認得
// 停止事件，新版會送 Shutdown 存檔後強制結束）；反安裝時傳 {app} 的版本。
//
// AllowOriginalUser 只在安裝階段為 True：ExecAsOriginalUser 在反安裝模式不可用，
// 反安裝直接走提權身分。
function RunEngineStop(const Helper: String; const AllowOriginalUser: Boolean): Boolean;
var
  Code: Integer;
  OriginalOk: Boolean;
begin
  Result := False;
  if not FileExists(Helper) then begin
    Log('找不到停止引擎的輔助程式：' + Helper);
    Exit;
  end;
  Code := 0;
  // Inno 的 Pascal 不保證 and 短路，先明確判斷再呼叫 ExecAsOriginalUser。
  // 文件註明極端情況下它會丟例外，不能讓例外中斷 PrepareToInstall。
  if AllowOriginalUser then begin
    try
      OriginalOk := ExecAsOriginalUser(Helper, '--stop', '', SW_HIDE,
        ewWaitUntilTerminated, Code);
    except
      OriginalOk := False;
      Log('ExecAsOriginalUser 失敗；改用提權身分執行 --stop');
    end;
  end else
    OriginalOk := False;
  if OriginalOk then
    Log(Format('ht-engine --stop（原使用者）結束：exit=%d', [Code]))
  else if Exec(Helper, '--stop', '', SW_HIDE, ewWaitUntilTerminated, Code) then
    Log(Format('ht-engine --stop（提權）結束：exit=%d', [Code]))
  else begin
    Log('無法執行 ht-engine --stop');
    Exit;
  end;
  Result := Code = 0;
end;

// 最後手段：--stop 無效時才直接結束行程。
//
// 先用 PowerShell 只停目前 session 的引擎與 launcher；PowerShell 不可用時
// 才退回 machine-wide taskkill，並在 log 寫清楚影響範圍。先關 launcher，
// 避免它又帶起引擎。
procedure KillEngineProcesses;
var
  Code: Integer;
begin
  Code := 1;
  if Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
      '-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -Command ' +
      '"$ErrorActionPreference=''Stop''; ' +
      '$s=[System.Diagnostics.Process]::GetCurrentProcess().SessionId; ' +
      'foreach ($n in @(''ht-engine'',''ht-engine-launcher'',''ht-settings-ui'',''ht-tsf-smoke'')) { ' +
      'try { Get-Process -Name $n -ErrorAction Stop | ' +
      'Where-Object { $_.SessionId -eq $s } | ' +
      'Stop-Process -Force -ErrorAction Stop } ' +
      'catch { if ($_.CategoryInfo.Category -eq ''ObjectNotFound'') { continue }; exit 2 } }; ' +
      'exit 0"',
      '', SW_HIDE, ewWaitUntilTerminated, Code) then begin
    if Code = 0 then begin
      Log('已用 PowerShell 結束目前 session 的 ht 引擎、launcher、設定 UI 與 smoke 工具；ht-settings-ui 未儲存的設定變更會遺失');
      Sleep(500);
      Exit;
    end;
    Log(Format('PowerShell 無法只停目前 session（exit %d）', [Code]));
  end;
  Log('改用 machine-wide taskkill（可能影響其他登入使用者）');
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM ht-engine-launcher.exe', '',
      SW_HIDE, ewWaitUntilTerminated, Code);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM ht-engine.exe', '',
      SW_HIDE, ewWaitUntilTerminated, Code);
  // 設定 UI 與 smoke 工具也是自家行程；它們不會持有全域熱鍵，但留著會在
  // 升級時載入舊 DLL，和新引擎混用。
  // 注意：強制結束 ht-settings-ui 會丟掉尚未儲存的設定變更；升級本來就會
  // 換掉 DLL，留著舊 UI 更危險，這裡選擇結束並在 log 說明取捨。
  Log('結束 ht-settings-ui：未儲存的設定變更會遺失');
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM ht-settings-ui.exe', '',
      SW_HIDE, ewWaitUntilTerminated, Code);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM ht-tsf-smoke.exe', '',
      SW_HIDE, ewWaitUntilTerminated, Code);
  Sleep(500);
end;

// 先 graceful（--stop），再確認行程真的結束；不得已才 taskkill。
//
// 回傳 False 代表「不能繼續覆蓋檔案」。`--stop` 本身失敗就一定回 False：
// 目前 session 的行程清單看不到其他 session 的引擎，不能只用它判斷成功。
function StopEngine(const Helper: String; const AllowOriginalUser: Boolean): Boolean;
var
  Stopped: Boolean;
begin
  Stopped := RunEngineStop(Helper, AllowOriginalUser);
  if not Stopped then
    Log('ht-engine --stop 失敗；安裝會停下來，不只用目前 session 的行程清單判斷');
  if EngineProcessesRunning then begin
    Log('--stop 之後仍有引擎行程；改用 taskkill（最後手段，可能損失最後一次 flush）');
    KillEngineProcesses;
  end;
  Result := Stopped and (not EngineProcessesRunning);
  if Result then begin
    Log('ht 相關行程（engine／launcher／settings-ui／smoke）都已結束，可以替換檔案');
    // RegisterHotKey 由載入 ht-tsf.dll 的宿主（explorer、Notepad 等）持有，
    // 安裝器不能安全關閉它們。升級後若熱鍵顯示 ALREADY_REGISTERED，記錄
    // 唯一可靠的做法，讓支援人員看得到。
    Log('提醒：若升級後熱鍵回報 ERROR_HOTKEY_ALREADY_REGISTERED，請關閉所有使用 ht 的程式或重新開機；安裝器只會停止 engine／launcher／settings-ui／smoke');
  end
  else
    Log('警告：ht 相關行程（engine／launcher／settings-ui／smoke）仍在執行；不覆蓋檔案');
end;

// 檔案複製之前唯一的動手時機。先停引擎，再清 .old-* 殘骸，
// 最後把四個程式檔讓開（其中兩個 TSF DLL 可能被載入，引擎與啟動器可能被執行）。
//
// 它從 {app} 執行並握著 ht-engine.exe；不先收掉，Inno 只能把舊檔改名成
// .old-<時間戳> 並排到重開機刪除，使用者會出現「DLL 是新的、引擎是舊的」
// 這種半套狀態。新版引擎會用身分檔比對版本與 SHA-256，接手時再擋一次。
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Dir: String;
begin
  Dir := ExpandConstant('{app}');
  // 用這次安裝帶來的新版執行 --stop，不依賴已安裝的那一份。
  ExtractTemporaryFile('ht-engine-stop.exe');
  if not StopEngine(ExpandConstant('{tmp}\ht-engine-stop.exe'), True) then begin
    // 還沒動任何檔案就停下來，不要留下「引擎被刪、DLL 已讓路」的半套狀態。
    // --stop 失敗或目前 session 看不到其他 session 的引擎都算失敗。
    Result := ExpandConstant('{cm:ErrEngineRunning}');
    Exit;
  end;
  SweepLeftovers(Dir);
  Result := ParkProtectedFiles(Dir);
end;

// 反安裝時 DLL 同樣可能被載著刪不掉：清殘骸、把仍在的程式檔排開機刪除，
// 最後收掉資料夾。檔案先登記、目錄後登記，PendingFileRenameOperations 會
// 照順序執行。
// 版本比較：只比數字段（x.y.z），pre-release 後綴忽略。
function VersionPart(const S: String; const Index: Integer): Integer;
var
  I, Part, Start: Integer;
  Num: String;
begin
  Result := 0;
  Part := 0;
  Start := 1;
  for I := 1 to Length(S) + 1 do begin
    if (I > Length(S)) or (S[I] = '.') or (S[I] = '-') then begin
      if Part = Index then begin
        Num := Copy(S, Start, I - Start);
        Result := StrToIntDef(Num, 0);
        Exit;
      end;
      Part := Part + 1;
      Start := I + 1;
      if (I <= Length(S)) and (S[I] = '-') then
        Exit;
    end;
  end;
end;

function CompareVersions(const A, B: String): Integer;
var
  I, PA, PB: Integer;
begin
  Result := 0;
  for I := 0 to 3 do begin
    PA := VersionPart(A, I);
    PB := VersionPart(B, I);
    if PA <> PB then begin
      if PA > PB then Result := 1 else Result := -1;
      Exit;
    end;
  end;
end;

// 降級防護：已安裝版本較新就拒絕（/AllowDowngrade=1 明確放行）。
function InitializeSetup: Boolean;
var
  Installed: String;
begin
  Result := True;
  GInstallSucceeded := False;
  if RegQueryStringValue(HKLM,
      'Software\Microsoft\Windows\CurrentVersion\Uninstall\{EF7AD1D4-1BA4-41AE-AD3A-768BEA4D64B4}_is1',
      'DisplayVersion', Installed) then begin
    if CompareVersions(Installed, '{#MyAppVersion}') > 0 then begin
      if ExpandConstant('{param:AllowDowngrade|0}') = '1' then
        Log('降級安裝（AllowDowngrade=1）：' + Installed + ' -> {#MyAppVersion}')
      else begin
        Log('拒絕降級：已安裝 ' + Installed + '，安裝程式 {#MyAppVersion}');
        if not WizardSilent then
          MsgBox(ExpandConstant('{cm:ErrDowngrade}'), mbError, MB_OK);
        Result := False;
      end;
    end;
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssDone then begin
    GInstallSucceeded := True;
    DeleteParkedFiles;
  end;
end;

// 安裝沒走到 ssDone（失敗／取消）就還原 park 的舊程式檔。
procedure DeinitializeSetup;
begin
  if (not GInstallSucceeded) and (GetArrayLength(GParkedFiles) > 0) then begin
    Log('安裝未完成，rollback 還原舊程式檔');
    RestoreParkedFiles;
  end;
end;

procedure CurUninstallStepChanged(CurStep: TUninstallStep);
var
  Dir: String;
  StopOk: Boolean;
begin
  if CurStep = usUninstall then begin
    StopOk := StopEngine(ExpandConstant('{app}\ht-engine.exe'), False);
    if not StopOk then
      Log('反安裝時無法完全停止引擎；仍繼續反安裝，刪不掉的檔案排開機刪除');
  end;
  if CurStep = usPostUninstall then begin
    Dir := ExpandConstant('{app}');
    SweepLeftovers(Dir);
    DeleteOrScheduleDelete(Dir + '\ht-tsf.dll');
    DeleteOrScheduleDelete(Dir + '\ht-tsf-x86.dll');
    DeleteOrScheduleDelete(Dir + '\ht-engine.exe');
    DeleteOrScheduleDelete(Dir + '\ht-engine-launcher.exe');

    RemoveDir(Dir + '\legal\licenses');
    RemoveDir(Dir + '\legal');
    if not RemoveDir(Dir) then
      if GScheduledDelete then begin
        if MoveFileExDelete(Dir, 0, MOVEFILE_DELAY_UNTIL_REBOOT) then
          Log('資料夾還不能刪，已登記下次開機刪除：' + Dir)
        else
          Log('資料夾刪不掉，登記開機刪除也失敗：' + Dir);
      end
      else
        Log('資料夾還有反安裝程式檔案，交給 Inno 收尾：' + Dir);
  end;
end;
