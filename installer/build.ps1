<#
.SYNOPSIS
    建置 HachiType 的可攜 payload 與 Inno Setup setup.exe。

.DESCRIPTION
    步驟：cargo build（x64 的 5 支執行檔與 x64 的 ht_tsf.dll 一次建完、
    i686 的 ht_tsf.dll 另一次、ht-tip-register）→ 使用或產生資料 manifest →
    暫存 payload（程式、資料、授權文件）→ check-payload.py → 選用簽章 →
    ISCC 編 installer/hachitype.iss。

    預設（-Stage All）維持一條龍：本機與 release.yml 都照舊。CI 的
    build-windows 拆成三個 job 時分別呼叫 -Stage X64（編譯 x64 與
    ht-tip-register）、-Stage X86（只編譯 i686 ht_tsf.dll）與 -Stage Package
    （從前兩個 job 上傳的 target/installer-input 收產物，做 payload、簽章與
    Inno 打包）。X64／X86 只把本次建置的產物複製到
    target/installer-input/<arch>/ 並寫 sha256sums.txt；Package 先驗那份
    清單再組 payload，跨 job 不再用 mtime 判斷新鮮度。

    執行檔與兩支 TSF DLL 都用 `--release` 建置（panic = unwind）。DLL 用
    `catch_unwind` 攔下 COM 邊界的 panic 回 HRESULT，不能 abort；執行檔不被
    宿主載入，`main` 裝的 panic hook 印一行 log 後 `abort()`，panic 時直接
    結束行程，也不會印 backtrace。

    版本號取自 workspace Cargo.toml 的 [workspace.package] version，可以是
    pre-release（例如 0.1.0-rc.1）。setup.exe 的 AppVersion 用完整版本，檔名也用
    完整版本，例如 hachitype-0.1.0-rc.1-x64-setup.exe；VersionInfoVersion 只吃四段
    數字 x.y.z.N，N 是 rc 序號（正式版為 0），例如 0.1.0-rc.9 是 0.1.0.9。

    安裝包帶一份 TSF 文字服務的 x64 與 i686 兩份：ht-tsf.dll、ht-tsf-x86.dll。
    TSF 依宿主行程的位元數載入對應的那一份；兩份共用同一個 CLSID，理由見
    docs/port/x86-tip.md。舊版 DLL 已移除。

    需要：
      - Visual Studio 2022 的 MSVC 工具鏈，Rust target x86_64-pc-windows-msvc 與
        i686-pc-windows-msvc（rustup target add i686-pc-windows-msvc）
      - Inno Setup 6（ISCC.exe 在 Program Files (x86)\Inno Setup 6 或 PATH）
      - 資料根目錄（預設讀 $env:HT_DATA_ROOT）
      - 選用：Windows SDK 的 signtool.exe（簽章時才需要）

.PARAMETER DataRoot
    資料根目錄，內含 build-zh、english、packs、models 與選用的 manifest.json。
    預設讀環境變數 HT_DATA_ROOT。搭配 -Manifest 時只需保留 shipped: true 的檔案。

.PARAMETER Stage
    All（預設，行為與舊版完全相同）、X64（只編譯 x64 與 ht-tip-register）、
    X86（只編譯 i686 ht_tsf.dll）、Package（不編譯，收 target/installer-input
    的產物做 payload、簽章與 setup.exe）。X64／X86 會把產物複製到
    target/installer-input/<arch>/，供 CI 上傳給 Package job。

.PARAMETER Certificate
    簽章用的 PFX 路徑。預設讀 HT_SIGN_CERT；沒給就輸出未簽章的 setup.exe。

.PARAMETER Manifest
    選用的既有資料 manifest。給定時直接複製這份 manifest，不再用
    `ht-cli data manifest` 重算；適合 CI 只帶 shipped: true 檔案、但仍要保留
    shipped: false 下載項 URL 的情況。預設讀 HT_DATA_MANIFEST。

.PARAMETER IsoVersion
    setup.exe 的 VersionInfoVersion，x.y.z 或 x.y.z.N。預設讀 HT_ISO_VERSION；
    都沒給時由完整版本推導：正式版是 x.y.z.0，
    x.y.z-rc.N 是 x.y.z.N。給三段時會補上從完整版本推出的 rc 序號，方便 CI
    只傳 x.y.z。檔名與顯示版本仍是完整版本。

.EXAMPLE
    # DataRoot 是 repo 外部的資料根目錄（外部參照；例如 WSL 的資料根目錄
    # 在 Windows 端是獨立磁碟機路徑）。
    .\installer\build.ps1 -DataRoot Z:\path\to\hachitype-data

.EXAMPLE
    # Cargo.toml 是 0.1.0-rc.1：VersionInfoVersion 0.1.0.1，檔名含 -rc.1。
    .\installer\build.ps1 -DataRoot Z:\path\to\hachitype-data -IsoVersion 0.1.0.1
#>

# 說明區塊必須是檔案的第一個元素，Get-Help 才讀得到，所以 #Requires 放在它
# 之後；PowerShell 允許 #Requires 出現在任何位置。
#Requires -Version 5.1

[CmdletBinding()]
param(
    [string]$DataRoot = $env:HT_DATA_ROOT,
    [string]$Configuration = 'release',
    [string]$Target = 'x86_64-pc-windows-msvc',
    [string]$TargetX86 = 'i686-pc-windows-msvc',
    [string]$TimestampUrl = 'http://timestamp.digicert.com',
    [string]$Certificate = $env:HT_SIGN_CERT,
    [string]$CertificatePassword = $env:HT_SIGN_PASSWORD,
    [string]$Manifest = $env:HT_DATA_MANIFEST,
    [string]$IsoVersion = $env:HT_ISO_VERSION,
    [string]$Iscc = $env:HT_ISCC,
    [switch]$SkipSign,
    # 放在最後，避免新增參數改變舊呼叫者的位置參數對應。
    [ValidateSet('All', 'X64', 'X86', 'Package')]
    [string]$Stage = 'All'
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Write-BreproHint {
    param([string]$Output)
    if ($Output -notmatch 'LNK1117' -and $Output -notmatch '(?i)/Brepro') {
        return
    }
    Write-Host ''
    Write-Host '!! 連結失敗訊息含有 LNK1117 或 /Brepro。'
    Write-Host '!! /Brepro 是微軟未公開的旗標，不是每一版 link.exe 都收；若錯誤是'
    Write-Host '!! 「未知選項」（LNK1117／unknown option／unrecognized option），表示'
    Write-Host '!! 這台機器的 link.exe 不吃它。處理步驟見 docs/release.md 的'
    Write-Host '!! 「可重現建置」：移除 .cargo/config.toml 兩個 windows-msvc target 的'
    Write-Host '!! -C link-arg=/Brepro，保留 /DEBUG:NONE；代價是 PE 的 TimeDateStamp'
    Write-Host '!! 回到連結當下時間，同一個 commit 重跑會有幾 bytes 的差異。'
    Write-Host '!! 其他連結錯誤（找不到 lib、符號未定義）與 /Brepro 無關，照一般方式修。'
    Write-Host ''
}

function Invoke-Checked {
    param(
        [Parameter(Mandatory)][string]$Label,
        [Parameter(Mandatory)][scriptblock]$Action,
        # cargo／link.exe 的 stderr 要留下來判斷（例如 link.exe 的 LNK1117）。
        # 只有原生工具帶這個開關：PowerShell cmdlet 的錯誤仍要在
        # $ErrorActionPreference = 'Stop' 下直接中止。
        [switch]$CaptureStderr
    )
    Write-Host "==> $Label"
    $output = @()
    if ($CaptureStderr) {
        $previous = $ErrorActionPreference
        # 'Stop' 會把原生指令的 stderr 當成終止錯誤，暫時放寬才拿得到
        # link.exe 的訊息；輸出仍逐行印回 log。
        $ErrorActionPreference = 'Continue'
        try {
            & $Action 2>&1 | Tee-Object -Variable output | ForEach-Object { Write-Host $_ }
        } finally {
            $ErrorActionPreference = $previous
        }
    } else {
        & $Action
    }
    $exitCode = Get-Variable LASTEXITCODE -ValueOnly -ErrorAction SilentlyContinue
    if ($null -ne $exitCode -and $exitCode -ne 0) {
        if ($CaptureStderr) { Write-BreproHint ($output | Out-String) }
        throw "$Label 失敗（結束碼 $exitCode）"
    }
}

$Root = Split-Path -Parent $PSScriptRoot
$TargetRoot = Join-Path $Root 'target'
$OutDir = Join-Path $TargetRoot 'installer'
$Payload = Join-Path $OutDir 'payload'
$HelperTarget = Join-Path $TargetRoot 'tip-register'
$HelperRelease = Join-Path $HelperTarget "$Target\$Configuration"
$ArtifactInput = Join-Path $TargetRoot 'installer-input'
$InputX64 = Join-Path $ArtifactInput 'x64'
$InputX86 = Join-Path $ArtifactInput 'x86'

# 三段式 CI 的開關。預設 All 與舊版完全相同；X64／X86 只編譯並把本次產物
# 放進 target/installer-input，Package 只組 payload 與 setup.exe。
$stageName = $Stage.ToLowerInvariant()
$doBuildX64 = $stageName -in @('all', 'x64')
$doBuildX86 = $stageName -in @('all', 'x86')
$doPackage = $stageName -in @('all', 'package')

$profileArgs = @()
if ($Configuration -eq 'release') {
    $profileArgs = @('--release')
} else {
    $profileArgs = @('--profile', $Configuration)
}

# 實際執行的 cargo 參數只定義一次，建置與錯誤訊息共用，避免兩者不一致。
#
# 只建出貨的 bin：dev 工具（candle-zh-check、ja-cost、ja-eval、jinen-eval、
# jinen-gate、zh-calibrate、zh-lexmerge、ht-jadic、ht-englishpack）已由各自
# 的 Cargo.toml 標 `required-features = ["dev"]`，
# 不帶 `--features dev` 的建置根本不會建它們，這裡不需要維護排除清單。
#
# x64 的 5 支 exe 與 ht_tsf.dll 一次建完（--bin 挑 exe、--lib 挑 DLL）：
# - 分兩次呼叫會讓 cargo 各自解一次 feature 集合與 unit 圖，第二次（只有
#   ht-tsf-dll）解出來的相依指紋和第一次不同，ht-core、ht-data、ht-infer、
#   ht-ja、ht-zh、ht-proto 全部重編一次。0.4.0/0.4.1 的 build-windows log
#   就是這樣多花一輪（本機 x86_64-pc-windows-msvc 交叉編譯實測：兩次呼叫
#   162 + 143 個 crate，單次呼叫 165 個，一趟完成）。
# - 不能改成「第二次也用同一組 -p 加 --lib」：實測 162 + 154 個 crate，比現行
#   還多。feature 範圍一致不等於指紋一致——`cdylib + rlib` 的 unit 不會拿到
#   `-C lto=thin`，整棵相依樹也跟著不帶 bitcode（`-C linker-plugin-lto`），
#   所以兩次呼叫的相依一定換指紋。DLL 外殼因此拆到 ht-tsf-dll（純 cdylib），
#   ht-tsf 只留 rlib，見根 Cargo.toml 的說明。
# - 合成單次後 4 支 exe 仍帶 bitcode、照樣吃 thin LTO；ht-tsf-smoke 的
#   .text 佈局會因為 `windows` crate 的 feature 聯集多一組而改變，這是
#   cargo 的事，不是行為改變。
# 單次呼叫用 --bin 逐一挑出貨的 target，--lib 讓 ht-tsf-dll 的 cdylib 被建出來。
$shippedBins = @(
    'ht-engine', 'ht-engine-launcher', 'ht-cli', 'ht-settings-ui', 'ht-tsf-smoke'
)
$shippedPackages = @(
    'ht-engine', 'ht-engine-launcher', 'ht-cli', 'ht-settings-ui', 'ht-tsf-smoke'
)
# payload 內的程式檔名與 cargo 產物名稱；validate-linux.sh 會逐字比對這些字串。
$programs = @(
    'ht-engine.exe', 'ht-engine-launcher.exe', 'ht-cli.exe',
    'ht-settings-ui.exe', 'ht-tsf-smoke.exe'
)
# ht-tsf-dll 是 cdylib，cargo 的產物是 ht_tsf.dll；payload 才改安裝腳本使用的名字。
$tsfLibName = 'ht_tsf.dll'
$cargoX64Args = @('build', '--locked') + $profileArgs + @(
    '--target', $Target
) + @($shippedPackages | ForEach-Object { '-p'; $_ }) + @(
    '-p', 'ht-tsf-dll'
) + @($shippedBins | ForEach-Object { '--bin'; $_ }) + @('--lib')
# 32 位元只有 ht-tsf.dll，同樣是 ht-tsf-dll 的 cdylib（不同的 target，重編是
# 必然，沒有快取可共用）。
$cargoTsfX86Args = @('build', '--locked') + $profileArgs + @(
    '--target', $TargetX86, '-p', 'ht-tsf-dll'
)
$cargoHelperArgs = @('build', '--locked') + $profileArgs + @(
    '--target', $Target,
    '--target-dir', $HelperTarget,
    '--manifest-path', (Join-Path $PSScriptRoot 'ht-tip-register\Cargo.toml')
)

function Format-CargoCommand {
    param([Parameter(Mandatory)][string[]]$Arguments)
    return 'cargo ' + ($Arguments -join ' ')
}

# 找檔失敗時列出目錄裡真正存在的 DLL／EXE，命名不符時不必再翻 CI 的整份 log。
function Get-ArtifactNames {
    param([Parameter(Mandatory)][string]$Directory)
    $names = @(Get-ChildItem -Path $Directory -File -ErrorAction SilentlyContinue |
        Where-Object { $_.Extension -in '.dll', '.exe' } |
        Select-Object -ExpandProperty Name | Sort-Object)
    if ($names.Count -eq 0) { return '（沒有 .dll 或 .exe）' }
    return ($names -join ', ')
}

# 靜態連結 CRT 的 rustflags 放在 .cargo/config.toml 的兩個 windows-msvc
# target，build.ps1 不再設定 RUSTFLAGS。CI 的 cargo run／cargo build 與這裡
# 共用同一組指紋，避免因環境變數不同而全量重編。
# 出貨條件見 docs/history.md：TSF DLL 不能依賴 vcruntime140.dll。

# 記錄本次建置起點（UTC），稍後 Copy-FreshArtifact 會驗證打包的 DLL／EXE 的
# mtime 晚於這個時間，拒絕 rust-cache 還原、但本次 cargo build 沒重編到的舊檔。
$buildStartedAt = (Get-Date).ToUniversalTime()

# 先建置，再解析輸出目錄。Resolve-ReleaseDir 只驗證既有產物；若在建置前呼叫，
# 乾淨的 runner 上必定找不到 target\<triple>\<profile>（RC1 在 build.ps1:107 失敗）。
# 這一步同時建出 5 支出貨 exe 與 x64 的 ht_tsf.dll（--lib 挑 ht-tsf-dll 的 cdylib）。
if ($doBuildX64) {
    Invoke-Checked '建置 workspace 程式' -CaptureStderr {
        & cargo @cargoX64Args
    }
}

# 32 位元的 TSF DLL。TSF 依宿主行程的位元數載入 TIP，沒有這一份，
# 舊版 Office 等 32 位元程式就看不到輸入法。引擎、CLI 與設定程式只有 x64 版。
# 兩支 DLL 與執行檔用同一組 release profile，理由見檔頭。
if ($doBuildX86) {
    Invoke-Checked '建置 x86 ht-tsf' -CaptureStderr {
        & cargo @cargoTsfX86Args
    }
}

# ht-tip-register 只跟著 x64 job 走；Package job 直接收它的產物。
if ($doBuildX64) {
    Invoke-Checked '建置 ht-tip-register' -CaptureStderr {
        & cargo @cargoHelperArgs
    }
}

# 預期輸出只在 target/<triple>/<profile>。絕不退回 target/<profile>：該目錄是
# rust-cache 可能還原的舊產物，曾讓安裝包打包到上一版的 ht_tsf.dll（0.1.2 的
# pipe debug log 因此沒進安裝包，見 fix-msi-stale-dll）。找不到就直接失敗，並
# 帶上剛才實際執行的 cargo 指令與 rustup target add，讓 CI log 能直接行動。
function Resolve-ReleaseDir {
    param(
        [Parameter(Mandatory)][string]$Triple,
        [Parameter(Mandatory)][string]$ProfileName,
        [Parameter(Mandatory)][string]$CargoCommand
    )
    $targeted = Join-Path $TargetRoot (Join-Path $Triple $ProfileName)
    if (Test-Path $targeted) { return $targeted }
    throw "找不到建置輸出 $targeted。實際執行：$CargoCommand。請先 rustup target add $Triple，並確認指令有 --target $Triple。"
}

$ReleaseDir = $null
$TsfDirX64 = $null
$TsfDirX86 = $null
if ($doBuildX64) {
    $ReleaseDir = Resolve-ReleaseDir $Target $Configuration (Format-CargoCommand $cargoX64Args)
    # x64 的 DLL 與 exe 同一次建置、同一個輸出目錄。
    $TsfDirX64 = $ReleaseDir
    Write-Host "==> 使用 x64 建置輸出 $ReleaseDir"
}
if ($doBuildX86) {
    $TsfDirX86 = Resolve-ReleaseDir $TargetX86 $Configuration (Format-CargoCommand $cargoTsfX86Args)
}

if ($doBuildX64) {
    # 出貨 bin 一定要在不帶 dev feature 的建置裡出現：dev 工具靠
    # `required-features = ["dev"]` 擋住，若有人把出貨 bin 誤標上去，上面的
    # cargo build 會直接報「requires the features: `dev`」；cargo 若改成靜默
    # 跳過，就在這裡用檔案存在與否擋下，不要把缺檔拖到 payload 的
    # Copy-FreshArtifact 才失敗。
    $missingBins = @($shippedBins | Where-Object { -not (Test-Path (Join-Path $ReleaseDir "$_.exe")) })
    if ($missingBins.Count -gt 0) {
        throw "出貨 bin 沒有建出來：$($missingBins -join '、')。$ReleaseDir 實際存在的檔案：$(Get-ArtifactNames $ReleaseDir)。dev-only bin 的 required-features 不能加到出貨 bin 上；cargo build 的實際指令：$(Format-CargoCommand $cargoX64Args)。"
    }
    Write-Host "==> 使用 x64 TSF 輸出 $TsfDirX64"
}
if ($doBuildX86) {
    Write-Host "==> 使用 x86 TSF 輸出 $TsfDirX86"
}

# 從建置輸出複製檔案到目的目錄，並確認它是本次 cargo build 產生的：
# 1) 有給 $BuiltAfter 時，mtime 必須晚於它（容忍 2 秒時鐘誤差），擋掉
#    rust-cache 還原但本次沒重編到的舊檔；Package 階段的來源是上一個 job
#    上傳的 artifact，跨 job 的檔案時間不可靠，改由 sha256sums.txt 驗證；
# 2) 複製後比對 SHA-256，確保目的目錄內就是剛驗證過的那份。
function Copy-FreshArtifact {
    param(
        [Parameter(Mandatory)][string]$Source,
        [Parameter(Mandatory)][string]$Destination,
        [Nullable[datetime]]$BuiltAfter = $null,
        [Parameter(Mandatory)][string]$Label
    )
    if (-not (Test-Path $Source)) {
        $directory = Split-Path -Parent $Source
        throw "$Label 不存在：$Source。目錄中實際存在的檔案：$(Get-ArtifactNames $directory)"
    }
    $item = Get-Item $Source
    if ($null -ne $BuiltAfter -and $item.LastWriteTimeUtc -lt $BuiltAfter.AddSeconds(-2)) {
        throw "$Label 的 mtime（$($item.LastWriteTimeUtc.ToString('o'))）早於本次建置起點（$($BuiltAfter.ToString('o'))），可能是 rust-cache 還原的舊檔，拒絕打包。"
    }
    $hash = (Get-FileHash -Algorithm SHA256 $Source).Hash
    Copy-Item $Source $Destination
    $copiedHash = (Get-FileHash -Algorithm SHA256 $Destination).Hash
    if ($hash -ne $copiedHash) {
        throw "$Label 複製到 $Destination 後 SHA-256 不符（來源 $hash，目的 $copiedHash）。"
    }
    Write-Host "    驗證 $Label：mtime $($item.LastWriteTimeUtc.ToString('o'))，SHA-256 $hash"
}

# X64／X86 階段把產物集中到 target/installer-input/<arch>/，連同 SHA-256
# 清單一起由上傳 artifact 帶到 Package job。Package 先驗清單再組 payload，
# 不靠跨 job 的 mtime。
function Write-ArtifactHashes {
    param([Parameter(Mandatory)][string]$Directory)
    $manifest = Join-Path $Directory 'sha256sums.txt'
    $lines = @(Get-ChildItem -Path $Directory -File |
        Where-Object { $_.Name -ne 'sha256sums.txt' } |
        Sort-Object Name |
        ForEach-Object {
            $hash = (Get-FileHash -Algorithm SHA256 $_.FullName).Hash.ToLowerInvariant()
            "$hash  $($_.Name)"
        })
    Set-Content -Path $manifest -Value $lines -Encoding ascii
    Write-Host "    寫入 $manifest（$($lines.Count) 個檔案）"
}

function Test-ArtifactHashes {
    param([Parameter(Mandatory)][string]$Directory)
    $manifest = Join-Path $Directory 'sha256sums.txt'
    if (-not (Test-Path $manifest)) {
        throw "找不到 artifact 清單 $manifest；X64／X86 job 的上傳或下載不完整。"
    }
    $count = 0
    foreach ($line in Get-Content $manifest -Encoding ascii) {
        if ([string]::IsNullOrWhiteSpace($line)) { continue }
        $parts = $line -split '\s+', 2
        if ($parts.Count -ne 2) { throw "artifact 清單格式錯誤：$line" }
        $expected = $parts[0].ToLowerInvariant()
        $name = $parts[1]
        $path = Join-Path $Directory $name
        if (-not (Test-Path $path)) { throw "artifact 缺少 $name（清單在 $manifest）" }
        $actual = (Get-FileHash -Algorithm SHA256 $path).Hash.ToLowerInvariant()
        if ($actual -ne $expected) {
            throw "artifact $name 的 SHA-256 不符：清單 $expected，實際 $actual"
        }
        $count++
    }
    if ($count -eq 0) { throw "artifact 清單 $manifest 是空的。" }
    Write-Host "    驗證 $Directory 的 sha256sums.txt 通過（$count 個檔案）"
}

# X64／X86 只編譯：把本次產物放進 target/installer-input，供 Package job 收。
# 這裡一定要驗 mtime，因為來源是 rust-cache 可能還原的 target 目錄；驗過的
# 檔案再寫 sha256sums.txt，Package 只信這份清單。
if (-not $doPackage) {
    if ($doBuildX64) {
        if (Test-Path $InputX64) { Remove-Item $InputX64 -Recurse -Force }
        New-Item -ItemType Directory -Path $InputX64 -Force | Out-Null
        foreach ($name in $programs) {
            Copy-FreshArtifact -Source (Join-Path $ReleaseDir $name) `
                -Destination (Join-Path $InputX64 $name) `
                -BuiltAfter $buildStartedAt -Label "x64 $name"
        }
        Copy-FreshArtifact -Source (Join-Path $TsfDirX64 $tsfLibName) `
            -Destination (Join-Path $InputX64 'ht-tsf.dll') `
            -BuiltAfter $buildStartedAt -Label "x64 $tsfLibName"
        Copy-FreshArtifact -Source (Join-Path $HelperRelease 'ht-tip-register.exe') `
            -Destination (Join-Path $InputX64 'ht-tip-register.exe') `
            -BuiltAfter $buildStartedAt -Label 'ht-tip-register.exe'
        Write-ArtifactHashes $InputX64
    }
    if ($doBuildX86) {
        if (Test-Path $InputX86) { Remove-Item $InputX86 -Recurse -Force }
        New-Item -ItemType Directory -Path $InputX86 -Force | Out-Null
        Copy-FreshArtifact -Source (Join-Path $TsfDirX86 $tsfLibName) `
            -Destination (Join-Path $InputX86 'ht-tsf-x86.dll') `
            -BuiltAfter $buildStartedAt -Label "x86 $tsfLibName"
        Write-ArtifactHashes $InputX86
    }
    Write-Host "==> $Stage 階段完成；產物在 $ArtifactInput"
    return
}

# Package 階段：不編譯，來源是上一個 job 的 artifact。先驗 SHA-256 清單。
# All 階段沒有這兩個目錄，不能驗；它直接用 target/<triple>/release。
if ($stageName -eq 'package') {
    if (-not (Test-Path $InputX64) -or -not (Test-Path $InputX86)) {
        throw "Package 階段需要 $InputX64 與 $InputX86；請確認 build-windows-x64／x86 的 artifact 已下載。"
    }
    Test-ArtifactHashes $InputX64
    Test-ArtifactHashes $InputX86
}

if (-not $DataRoot) {
    throw '沒有資料根目錄：設定 HT_DATA_ROOT 或傳 -DataRoot。'
}
if (-not (Test-Path $DataRoot)) {
    throw "資料根目錄不存在：$DataRoot"
}

# 版本：只認 workspace.package 的 version。完整版本可以有 pre-release 後綴，
# 例如 0.1.0-rc.1；VersionInfoVersion 用四段，第四段是 rc 序號。
$match = Select-String -Path (Join-Path $Root 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' -List
if (-not $match) { throw 'Cargo.toml 找不到 [workspace.package] version' }
$Version = $match.Matches[0].Groups[1].Value
if ($Version -notmatch '^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$') {
    throw "版本必須是 x.y.z 或 x.y.z-<pre-release>（Cargo.toml 是 $Version）。"
}

$versionParts = $Version -split '-', 2
$rcNumber = 0
if ($versionParts.Count -gt 1) {
    if ($versionParts[1] -match '^rc\.(\d+)$') {
        $rcNumber = [int]$matches[1]
    } else {
        throw "不支援的 pre-release：$($versionParts[1])。目前只認 rc.<序號>（Cargo.toml 是 $Version）。"
    }
}

# CI 到這裡仍只傳三段；補上 rc 序號，讓相鄰 rc 的 VersionInfoVersion 不同。
if (-not $IsoVersion) {
    $IsoVersion = $versionParts[0]
}
if ($IsoVersion -match '^\d+\.\d+\.\d+$') {
    $IsoVersion = "$IsoVersion.$rcNumber"
}
if ($IsoVersion -notmatch '^\d+\.\d+\.\d+\.\d+$') {
    throw "VersionInfoVersion 必須是 x.y.z 或 x.y.z.n（目前是 $IsoVersion）；pre-release 後綴只留在檔名與顯示版本。"
}
Write-Host "==> 發佈版本 $Version（VersionInfoVersion $IsoVersion）"

Write-Host '==> 暫存 payload'
if (Test-Path $Payload) { Remove-Item $Payload -Recurse -Force }
New-Item -ItemType Directory -Path $Payload | Out-Null

# ht-tsf-dll 是 cdylib，`[lib] name = "ht_tsf"`，Cargo 的產物因此是 ht_tsf.dll；
# payload 內才改成安裝腳本使用的 ht-tsf.dll／ht-tsf-x86.dll。
# 其餘 bin target 保留連字號：ht-engine.exe、ht-engine-launcher.exe、
# ht-cli.exe、ht-settings-ui.exe、ht-tsf-smoke.exe，已用 cargo metadata 確認。
# All 階段直接從 target/<triple>/release 收；Package 階段從上一個 job 的
# target/installer-input 收，並用 sha256sums.txt 取代 mtime 驗證。
if ($stageName -eq 'package') {
    $programSourceDir = $InputX64
    $tsfX64Source = Join-Path $InputX64 'ht-tsf.dll'
    $tsfX86Source = Join-Path $InputX86 'ht-tsf-x86.dll'
    $helperSource = Join-Path $InputX64 'ht-tip-register.exe'
    $artifactBuiltAfter = $null
} else {
    $programSourceDir = $ReleaseDir
    $tsfX64Source = Join-Path $TsfDirX64 $tsfLibName
    $tsfX86Source = Join-Path $TsfDirX86 $tsfLibName
    $helperSource = Join-Path $HelperRelease 'ht-tip-register.exe'
    $artifactBuiltAfter = $buildStartedAt
}
foreach ($name in $programs) {
    Copy-FreshArtifact -Source (Join-Path $programSourceDir $name) `
        -Destination (Join-Path $Payload $name) `
        -BuiltAfter $artifactBuiltAfter -Label $name
}

Copy-FreshArtifact -Source $tsfX64Source `
    -Destination (Join-Path $Payload 'ht-tsf.dll') `
    -BuiltAfter $artifactBuiltAfter -Label "x64 $tsfLibName"

# x86 的 DLL 也改名進 payload；兩份放在同一個目錄，檔名必須分得出架構。
Copy-FreshArtifact -Source $tsfX86Source `
    -Destination (Join-Path $Payload 'ht-tsf-x86.dll') `
    -BuiltAfter $artifactBuiltAfter -Label "x86 $tsfLibName"

# ht-tip-register 用獨立 target-dir，同樣驗證是本次建置（或 x64 job）的產物。
Copy-FreshArtifact -Source $helperSource `
    -Destination (Join-Path $Payload 'ht-tip-register.exe') `
    -BuiltAfter $artifactBuiltAfter -Label 'ht-tip-register.exe'

# 安裝後診斷腳本不是 cargo 產物，直接從 installer/ 複製進 payload；
# hachitype.iss 的 [Files] 與 check-payload.py 都靠這個檔名。
$doctorScript = Join-Path $PSScriptRoot 'post-install-doctor.ps1'
if (-not (Test-Path $doctorScript)) {
    throw "找不到安裝後診斷腳本：$doctorScript"
}
Copy-Item $doctorScript (Join-Path $Payload 'post-install-doctor.ps1') -Force

$dataStage = Join-Path $Payload 'data'
New-Item -ItemType Directory -Path $dataStage | Out-Null

$cli = Join-Path $programSourceDir 'ht-cli.exe'
$manifestPath = Join-Path $dataStage 'manifest.json'
if ($Manifest) {
    if (-not (Test-Path $Manifest)) { throw "指定的資料 manifest 不存在：$Manifest" }
    Invoke-Checked '複製既有資料 manifest' { Copy-Item $Manifest $manifestPath -Force }
} else {
    Invoke-Checked '產生資料 manifest' {
        & $cli data manifest $DataRoot --out $manifestPath
    }
}

$manifestData = Get-Content $manifestPath -Raw | ConvertFrom-Json
$shipped = @($manifestData.files | Where-Object { $_.shipped })
if ($shipped.Count -eq 0) { throw 'manifest 沒有任何 shipped: true 的檔案' }
foreach ($entry in $shipped) {
    $relative = $entry.path -replace '/', '\'
    $source = Join-Path $DataRoot $relative
    $destination = Join-Path $dataStage $relative
    if (-not (Test-Path $source)) { throw "manifest 列出的檔案不存在：$source" }
    New-Item -ItemType Directory -Path (Split-Path -Parent $destination) -Force | Out-Null
    Copy-Item $source $destination
}
Invoke-Checked '驗證暫存資料' {
    & $cli data verify $dataStage --manifest $manifestPath
}

# 授權文件：payload 內的路徑與 repo 相同（LICENSE、NOTICE、legal/...），
# 這樣 check-payload.py 可以直接比對雜湊，hachitype.iss 也照同一組相對路徑引用。
Write-Host '==> 暫存授權文件'
$legalStage = Join-Path $Payload 'legal'
$licenseStage = Join-Path $legalStage 'licenses'
New-Item -ItemType Directory -Path $licenseStage -Force | Out-Null
foreach ($name in @('LICENSE', 'NOTICE')) {
    $source = Join-Path $Root $name
    if (-not (Test-Path $source)) { throw "缺少授權文件 $name（$source）" }
    Copy-Item $source $Payload
}
foreach ($name in @('THIRD-PARTY-NOTICES.md', 'RUST-THIRD-PARTY-NOTICES.md')) {
    $notices = Join-Path $Root "legal\$name"
    if (-not (Test-Path $notices)) {
        throw "缺少授權文件 legal\$name（$notices）"
    }
    Copy-Item $notices $legalStage
}
$licenseFiles = @(Get-ChildItem -Path (Join-Path $Root 'legal\licenses') -File)
if ($licenseFiles.Count -eq 0) {
    throw 'legal\licenses 沒有任何授權全文，拒絕產生安裝包'
}
foreach ($file in $licenseFiles) { Copy-Item $file.FullName $licenseStage }
Write-Host "    授權全文 $($licenseFiles.Count) 份"

$python = Get-Command python -ErrorAction SilentlyContinue
if ($python) {
    # Windows 的 Python 3.12 預設用 cp1252 輸出，腳本印中文會 UnicodeEncodeError。
    # 這兩個變數讓 stdout／stderr 走 UTF-8；腳本本身也有 reconfigure 保護。
    $env:PYTHONUTF8 = '1'
    $env:PYTHONIOENCODING = 'utf-8'
    Invoke-Checked '檢查 hachitype.iss 引用與 payload 一致' {
        & $python.Source (Join-Path $PSScriptRoot 'check-payload.py') $Payload
    }
} else {
    Write-Warning '找不到 python；跳過 check-payload.py（ISCC 仍會擋掉缺少的檔案）'
}

# 簽章：PFX 匯入 CurrentUser\My 後用 thumbprint 簽，密碼不進 signtool
# 命令列（/p 會出現在行程清單）。簽完逐檔 signtool verify；憑證在腳本
# 結尾從憑證庫移除，PFX 檔由 CI 清理 step 刪除。
$script:SigningThumbprint = $null
function Initialize-Signing {
    if ($SkipSign -or -not $Certificate) { return $null }
    $signtool = Get-Command signtool.exe -ErrorAction SilentlyContinue
    if (-not $signtool) {
        throw '指定了簽章憑證但找不到 signtool.exe；請安裝 Windows SDK 或加 -SkipSign。'
    }
    $secure = if ($CertificatePassword) {
        ConvertTo-SecureString $CertificatePassword -AsPlainText -Force
    } else { $null }
    $imported = Import-PfxCertificate -FilePath $Certificate `
        -CertStoreLocation 'Cert:\CurrentUser\My' -Password $secure
    $script:SigningThumbprint = $imported.Thumbprint
    Write-Host "簽章憑證 thumbprint：$($script:SigningThumbprint)"
    return $signtool.Source
}
function Invoke-SignAndVerify {
    param([string]$Signtool, [string]$Path, [string]$Label)
    $signArgs = @('sign', '/fd', 'sha256', '/tr', $TimestampUrl, '/td', 'sha256',
        '/sha1', $script:SigningThumbprint)
    Invoke-Checked "簽章 $Label" { & $Signtool @signArgs $Path }
    Invoke-Checked "驗證簽章 $Label" { & $Signtool verify /pa /v $Path }
}
function Remove-SigningCertificate {
    if ($script:SigningThumbprint) {
        $certPath = "Cert:\CurrentUser\My\$($script:SigningThumbprint)"
        if (Test-Path $certPath) {
            Remove-Item $certPath -Force
            Write-Host '已從憑證庫移除簽章憑證'
        }
        $script:SigningThumbprint = $null
    }
}

$signtoolPath = Initialize-Signing
if ($signtoolPath) {
    # 兩份 TSF DLL 都要簽章，與 docs/install.md 的簽章清單一致。
    $tsfDllNames = @('ht-tsf.dll', 'ht-tsf-x86.dll')
    foreach ($name in @($programs + $tsfDllNames + 'ht-tip-register.exe')) {
        Invoke-SignAndVerify $signtoolPath (Join-Path $Payload $name) $name
    }
} else {
    Write-Warning '未指定簽章憑證：setup.exe 與執行檔維持未簽章，SmartScreen 會顯示警告；Release 說明會標明「未簽章」（CI-1）。'
}

# 找 ISCC.exe：-Iscc／HT_ISCC 優先，其次 PATH，最後是 Inno Setup 6 的預設安裝路徑。
if (-not $Iscc) {
    $command = Get-Command ISCC.exe -ErrorAction SilentlyContinue
    if ($command) { $Iscc = $command.Source }
}
if (-not $Iscc) {
    $candidates = @()
    if (${env:ProgramFiles(x86)}) {
        $candidates += (Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe')
    }
    if ($env:ProgramFiles) {
        $candidates += (Join-Path $env:ProgramFiles 'Inno Setup 6\ISCC.exe')
    }
    if ($env:LOCALAPPDATA) {
        $candidates += (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe')
    }
    foreach ($candidate in $candidates) {
        if (Test-Path $candidate) {
            $Iscc = $candidate
            break
        }
    }
}
if (-not $Iscc -or -not (Test-Path $Iscc)) {
    throw '找不到 ISCC.exe；請安裝 Inno Setup 6（choco install innosetup -y）或傳 -Iscc。'
}

New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
$setup = Join-Path $OutDir "hachitype-$Version-x64-setup.exe"
$isccArgs = @("/DMyAppVersion=$Version", "/DIsoVersion=$IsoVersion",
    "/DPayloadDir=$Payload", "/O$OutDir")
if ($signtoolPath) {
    # SignedUninstaller：uninstaller 由 Inno 用同一個 signtool 指令簽；
    # 指令只帶 thumbprint，不帶 PFX 路徑／密碼。
    $isccArgs += '/DSignUninstaller'
    $isccArgs += "/Shtsign=$signtoolPath sign /fd sha256 /tr $TimestampUrl /td sha256 /sha1 $($script:SigningThumbprint) `$f"
}
Invoke-Checked '建置 setup.exe' {
    & $Iscc @isccArgs (Join-Path $PSScriptRoot 'hachitype.iss')
}
if (-not (Test-Path $setup)) {
    throw "ISCC 結束但找不到預期的 setup.exe：$setup"
}

if ($signtoolPath) {
    Invoke-SignAndVerify $signtoolPath $setup 'setup.exe'
}
Remove-SigningCertificate

$size = [math]::Round((Get-Item $setup).Length / 1MB, 1)
Write-Host ''
Write-Host "完成：$setup（$size MiB）"
Write-Host "    發佈版本 $Version；VersionInfoVersion $IsoVersion"
Write-Host '安裝：hachitype-<version>-x64-setup.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /LOG=install.log'
Write-Host '移除："C:\Program Files\hachitype\unins000.exe" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART'
