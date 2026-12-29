# =====================================================================
#  Chay-3-Phien-Live.bat (hybrid BAT + PowerShell, mot file duy nhat)
#  1) TP Audio Router   (mic + loc on + tron PCM cho 3 phien)
#  2) LANStream P1/P2/P3 (cung 1 app LANStream.exe, 3 profile rieng)
#  3) tiktokTP P1/P2/P3  (cung 1 app tiktokTP.exe, 3 profile rieng)
#  Tong cong 3 app / 7 tien trinh chinh. Khong can Voicemeeter/VB-Cable.
# =====================================================================
$ErrorActionPreference = 'Stop'

$ports = @(47611, 47612, 47613)

function Info([string]$msg) { Write-Host ("[LIVE3] " + $msg) }
function Fail([string]$msg) { Write-Host ("[LIVE3][LOI] " + $msg) -ForegroundColor Red; exit 1 }

$router   = Join-Path $env:USERPROFILE 'Desktop\tp-audio-router\dist\tp-audio-router.exe'
$tiktok = $env:TP_CONTROL_CENTER
if (!(Test-Path -LiteralPath $router)) { $router = Join-Path ([Environment]::GetFolderPath('Desktop')) 'tp-audio-router.exe' }

$lanstream = Join-Path $env:LOCALAPPDATA 'Programs\LANStream\LANStream.exe'

if (-not (Test-Path -LiteralPath $router))   { Fail "Khong tim thay TP Audio Router: $router" }
if (-not (Test-Path -LiteralPath $lanstream)) { Fail "Khong tim thay LANStream: $lanstream (hay chay Cai-dat-LANStream-3Profile.bat)" }
if (-not (Test-Path -LiteralPath $tiktok))   { Fail "Khong tim thay tiktokTP: $tiktok" }

function Get-ProfileProcess([string]$procName, [int]$slot) {
    # Unary comma keeps the result an array even when 0 or 1 process matches,
    # so callers can always use .Count reliably on Windows PowerShell 5.1.
    $found = @(Get-CimInstance Win32_Process -Filter ("Name='" + $procName + "'") -ErrorAction SilentlyContinue |
        Where-Object { $_.CommandLine -and $_.CommandLine -match ("--profile=" + $slot + "(\s|$)") })
    return ,$found
}

# ---------------------------------------------------------------- 1/4
Info 'Buoc 1/4: TP Audio Router (mic + loc on + PCM)'
$routerProc = @(Get-Process -Name 'tp-audio-router' -ErrorAction SilentlyContinue)
if ($routerProc.Count -eq 0) {
    Start-Process -FilePath $router -WorkingDirectory (Split-Path $router -Parent)
    Info '  Da khoi dong TP Audio Router.'
} else {
    Info ("  TP Audio Router dang chay san (PID " + $routerProc[0].Id + ").")
}

Info '  Cho router mo du 3 cong PCM ...'
$deadline = (Get-Date).AddSeconds(25)
$listening = @()
do {
    $owners = @(Get-Process -Name 'tp-audio-router' -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Id)
    try {
        $health = Get-Content -Raw -LiteralPath "$env:LOCALAPPDATA\TPHealth\router.json" -ErrorAction Stop | ConvertFrom-Json
        if ($owners -contains $health.pid -and $health.slots.Count -eq 3) {
            $ports = @($health.slots | ForEach-Object { [int]$_.port })
        }
    } catch {}
    $listening = @($ports | Select-Object -Unique | Where-Object {
        $_ -gt 0 -and (Get-NetTCPConnection -State Listen -LocalAddress 127.0.0.1 -LocalPort $_ -ErrorAction SilentlyContinue |
            Where-Object { $owners -contains $_.OwningProcess })
    })
    if ($listening.Count -eq 3) { break }
    Start-Sleep -Milliseconds 300
} while ((Get-Date) -lt $deadline)
if ($listening.Count -ne 3) {
    Fail ("Router chua mo du 3 cong PCM (dang mo: " + ($listening -join ', ') + "). Xem cua so TP Audio Router.")
}
Info '  Router OK: 3 cong PCM da san sang.'
# ---------------------------------------------------------------- 2/4
Info 'Buoc 2/4: mo 3 LANStream (P1 / P2 / P3)'
$lsDir = Split-Path $lanstream -Parent
for ($n = 1; $n -le 3; $n++) {
    $running = Get-ProfileProcess 'LANStream.exe' $n
    if ($running.Count -gt 0) {
        Info ("  LANStream P" + $n + " dang chay san (PID " + $running[0].ProcessId + ").")
    } else {
        Start-Process -FilePath $lanstream -ArgumentList @("--profile=$n", '--mode=receiver','--resume-source') -WorkingDirectory $lsDir
        Info ("  Da khoi dong LANStream P" + $n + ".")
        Start-Sleep -Milliseconds 1200
    }
}

# Cho 3 tien trinh LANStream len that su (khong bat thu nguon thay nguoi dung).
$deadline = (Get-Date).AddSeconds(15)
do {
    $lsAlive = @(1..3 | Where-Object { (Get-ProfileProcess 'LANStream.exe' $_).Count -gt 0 })
    if ($lsAlive.Count -eq 3) { break }
    Start-Sleep -Milliseconds 300
} while ((Get-Date) -lt $deadline)
if ($lsAlive.Count -ne 3) {
    Fail ("LANStream moi co " + $lsAlive.Count + "/3 profile chay. Kiem tra lai.")
}
Info '  3 LANStream da chay (P1, P2, P3).'

# ---------------------------------------------------------------- 3/4
Info 'Buoc 3/4: mo 3 tiktokTP (P1 / P2 / P3)'
$env:ELECTRON_RUN_AS_NODE = ''
$tpDir = Split-Path $tiktok -Parent
for ($n = 1; $n -le 3; $n++) {
    $running = Get-ProfileProcess 'tiktokTP.exe' $n
    if ($running.Count -gt 0) {
        Info ("  tiktokTP P" + $n + " dang chay san (PID " + $running[0].ProcessId + ").")
    } else {
        Start-Process -FilePath $tiktok -ArgumentList @("--profile=$n") -WorkingDirectory $tpDir
        Info ("  Da khoi dong tiktokTP P" + $n + ".")
        Start-Sleep -Milliseconds 2500
    }
}

# ---------------------------------------------------------------- 4/4
Info 'Buoc 4/4: cho 3 tiktokTP nap xong va ket noi router (toi da 45 giay)...'
$deadline = (Get-Date).AddSeconds(45)
$tpAlive = @()
$connCount = 0
do {
    $tpAlive = @(1..3 | Where-Object { (Get-ProfileProcess 'tiktokTP.exe' $_).Count -gt 0 })
    $connections = @(Get-NetTCPConnection -State Established -ErrorAction SilentlyContinue |
        Where-Object { ($ports -contains $_.RemotePort) -and ($ports -notcontains $_.LocalPort) -and $_.RemoteAddress -in @('127.0.0.1','::1','::ffff:127.0.0.1') })
    $connCount = @($connections | Select-Object -ExpandProperty RemotePort -Unique).Count
    if ($tpAlive.Count -eq 3 -and $connCount -ge 3) { break }
    Start-Sleep -Milliseconds 500
} while ((Get-Date) -lt $deadline)

Write-Host ''
Info '================ TRANG THAI ================'
$rp = @(Get-Process -Name 'tp-audio-router' -ErrorAction SilentlyContinue)
if ($rp.Count -gt 0) { Info ("  TP Audio Router : DANG CHAY (PID " + $rp[0].Id + "), 3 cong PCM " + ($ports -join ', ')) }
else { Info '  TP Audio Router : KHONG CHAY' }
for ($n = 1; $n -le 3; $n++) {
    $ls = Get-ProfileProcess 'LANStream.exe' $n
    $tp = Get-ProfileProcess 'tiktokTP.exe' $n
    $lsTxt = if ($ls.Count -gt 0) { "DANG CHAY (PID " + $ls[0].ProcessId + ")" } else { "KHONG CHAY" }
    $tpTxt = if ($tp.Count -gt 0) { "DANG CHAY (PID " + $tp[0].ProcessId + ")" } else { "KHONG CHAY" }
    Info ("  P" + $n + " -> LANStream: " + $lsTxt + "  |  tiktokTP: " + $tpTxt)
}
Info ("  Ket noi PCM (tiktokTP -> router): " + $connCount + "/3")
Write-Host ''

if ($tpAlive.Count -ne 3) {
    Fail ("Chi co " + $tpAlive.Count + "/3 tiktokTP dang chay. Xem log tai src\.userdata\logs.")
}
if ($connCount -lt 3) {
    Write-Host '[LIVE3][CANH BAO] 3 tiktokTP da mo nhung chua du 3 ket noi PCM toi router (co the do dang khoi dong cham hoac MediaSDK loi).' -ForegroundColor Yellow
    Write-Host '[LIVE3]           Xem cua so TP Audio Router / log tiktokTP; thu chay lai file bat nay sau vai giay.' -ForegroundColor Yellow
    exit 2
}

Info 'OK: ca 3 phien da san sang. Buoc tiep theo:'
Info '  - LANStream P1/P2/P3: tu noi lai nguon da nho. Lan dau chon dung tung may gui.'
Info '  - tiktokTP: P1 dang nhap san; P2/P3 quet QR rieng neu dang o man Sign In.'
Info '  - Kiem tra VU mic (vo tay/keo ghe -> chi mo khi co giong) va VU LAN tung phien.'
Info '  - Sau do bam LIVE tung phien (nen bat P1 truoc, on dinh roi P2, P3).'
exit 0
