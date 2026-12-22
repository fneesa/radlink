# Installs, checks, updates and removes RADLINK on this machine. For CI and test machines only:
# it needs administrator rights and deletes %ProgramData%\RADLINK at the end.
# -Next is a newer installer, -Broken an even newer one whose gateway does not work.
param(
    [Parameter(Mandatory)][string]$Setup,
    [Parameter(Mandatory)][string]$Next,
    [Parameter(Mandatory)][string]$Broken
)
$ErrorActionPreference = 'Stop'
$data = "$env:ProgramData\RADLINK"
$app = "$env:ProgramFiles\RADLINK"
$url = 'http://127.0.0.1:8100'

function Check([bool]$ok, [string]$what) {
    if (-not $ok) { throw "FAILED: $what" }
    Write-Host "ok: $what"
}
function Run([string]$file, [string]$log) {
    $p = Start-Process $file -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/LOG=$log" -Wait -PassThru
    if ($p.ExitCode -ne 0) { Get-Content $log -Tail 40 | Write-Host }
    $p.ExitCode
}
function Status([string]$token) {
    (Invoke-WebRequest "$url/api/status" -Headers @{ Authorization = "Bearer $token" } -SkipHttpErrorCheck).StatusCode
}
if (Test-Path $data) { throw "$data exists; not a clean test machine" }

# A folder prepared by someone else must not stay open to them.
New-Item -ItemType Directory $data | Out-Null
icacls $data /grant '*S-1-5-32-545:(OI)(CI)F' | Out-Null

Check ((Run $Setup "$env:TEMP\install.log") -eq 0) 'installs'
$svc = Get-CimInstance Win32_Service -Filter "Name='RadlinkGateway'"
Check ($svc.State -eq 'Running' -and $svc.StartMode -eq 'Auto') 'service runs and starts with Windows'
Check ($svc.StartName -eq 'NT SERVICE\RadlinkGateway') "service has its own account ($($svc.StartName))"
Check ((Invoke-RestMethod "$url/healthz") -eq 'ok') 'gateway answers'
$ready = (Invoke-WebRequest "$url/readyz" -SkipHttpErrorCheck).Content | ConvertFrom-Json
Check ($ready.mode -eq 'SIMULATION' -and $ready.subsystems.audit.ok) 'simulation, and the audit log is stored'

$login = Get-Content "$data\FIRST-LOGIN.txt"
$admin = ($login | Select-String '^admin: (.+)$').Matches.Groups[1].Value
Check ((Status $admin) -eq 200) 'the generated admin token works'
Check ((Status 'wrong-token-0123456789') -eq 401) 'another token does not'

foreach ($f in '', '\FIRST-LOGIN.txt', '\tokens', '\gateway.toml', '\audit\gateway-audit.jsonl') {
    $who = (Get-Acl "$data$f").Access | Where-Object AccessControlType -eq 'Allow' |
        ForEach-Object { $_.IdentityReference.Translate([System.Security.Principal.SecurityIdentifier]).Value } | Sort-Object -Unique
    $strangers = $who | Where-Object { $_ -notin 'S-1-5-18', 'S-1-5-32-544' -and $_ -notlike 'S-1-5-80-*' }
    Check (-not $strangers) "only administrators and the service can open '$data$f' $strangers"
    if ($f -eq '\FIRST-LOGIN.txt') { Check (-not ($who -like 'S-1-5-80-*')) 'the service cannot read the clear-text tokens' }
}

$sw = [Diagnostics.Stopwatch]::StartNew()
Stop-Service RadlinkGateway
Check ($sw.Elapsed.TotalSeconds -lt 10) "stops in $([int]$sw.Elapsed.TotalMilliseconds) ms"
& "$app\radlink-gateway.exe" --verify-audit "$data\audit\gateway-audit.jsonl"
Check ($LASTEXITCODE -eq 0) 'audit log is intact after a stop'

Add-Content "$data\gateway.toml" 'not valid'
Start-Service RadlinkGateway -ErrorAction SilentlyContinue
Start-Sleep 2
Check ((Get-Service RadlinkGateway).Status -ne 'Running') 'a broken configuration does not run'
Check ((Get-Content "$data\logs\service-error.txt" -Raw) -match 'configuration') 'and the reason is written down'
(Get-Content "$data\gateway.toml") | Where-Object { $_ -ne 'not valid' } | Set-Content "$data\gateway.toml"

# Update while the service runs. The owner's files must survive.
Start-Service RadlinkGateway
Remove-Item "$data\FIRST-LOGIN.txt"
$before = Get-FileHash "$data\tokens", "$data\gateway.toml"
Check ((Run $Setup "$env:TEMP\update.log") -eq 0) 'installs over a running version'
$after = Get-FileHash "$data\tokens", "$data\gateway.toml"
Check (-not (Compare-Object $before.Hash $after.Hash)) 'configuration and tokens are unchanged'
Check (-not (Test-Path "$data\FIRST-LOGIN.txt")) 'no new tokens were made'
Check ((Status $admin) -eq 200) 'the old token still works'

# Automatic updates, run by the real scheduled task against a local copy of the release page.
$task = 'RADLINK Update'
$log = "$app\update\update.log"
$feed = Join-Path $env:TEMP 'feed'
$done = 'up to date$|has to wait|failed|is installed$'
function Outcomes { if (Test-Path $log) { @(Get-Content $log | Select-String $done) } else { @() } }
function RunTask {
    $n = @(Outcomes).Count
    Start-ScheduledTask $task
    $end = (Get-Date).AddSeconds(180)
    while (@(Outcomes).Count -eq $n) {
        if ((Get-Date) -gt $end) { Get-Content $log -ErrorAction SilentlyContinue; throw 'FAILED: the update task did not finish' }
        Start-Sleep 1
    }
    $line = @(Outcomes)[-1].Line
    Write-Host "   log: $line"
    $line
}
function Publish([string]$file, [string]$version, [string]$private) {
    New-Item -ItemType Directory -Force "$feed\latest\download", "$feed\download\v$version" | Out-Null
    Copy-Item $file "$feed\download\v$version\radlink-setup-x64.exe"
    $env:RADLINK_UPDATE_KEY = $private
    & "$app\radlink-updater.exe" --manifest $file $version | Set-Content "$feed\latest\download\update.txt"
    Remove-Item Env:RADLINK_UPDATE_KEY
}
function UpdateFrom([string]$public) {
    $a = New-ScheduledTaskAction -Execute "$app\radlink-updater.exe" -Argument "--update --feed http://127.0.0.1:8199 --key $public"
    Set-ScheduledTask $task -Action $a | Out-Null
    RunTask
}
function Version { (Get-Content "$app\version.txt" -Raw).Trim() }
function NewKey { (& "$app\radlink-updater.exe" --new-key) | ForEach-Object { $_.Split(' ')[1] } }

$t = Get-ScheduledTask $task
Check ($t.Principal.UserId -in 'SYSTEM', 'S-1-5-18' -and $t.Settings.StartWhenAvailable) 'the update task is there'
$first = Version
RunTask | Out-Null
Check ((Version) -eq $first) 'the task runs as installed and changes nothing without a newer release'

$private, $public = NewKey
$otherPrivate, $otherPublic = NewKey
New-Item -ItemType Directory -Force $feed | Out-Null
$web = Start-Process python -ArgumentList '-m', 'http.server', '8199', '--bind', '127.0.0.1', '--directory', $feed -PassThru -WindowStyle Hidden
Start-Sleep 2
Publish $Next '0.1.9999998' $otherPrivate
Check ((UpdateFrom $public) -match 'not signed' -and (Version) -eq $first) 'an update signed by someone else is refused'
Publish $Next '0.1.9999998' $private
$f = [IO.File]::Open("$feed\download\v0.1.9999998\radlink-setup-x64.exe", 'Open', 'ReadWrite')
$f.Position = 1000000
$b = $f.ReadByte()
$f.Position = 1000000
$f.WriteByte($b -bxor 1)
$f.Close()
Check ((UpdateFrom $public) -match 'not the signed one' -and (Version) -eq $first) 'a changed installer is refused'
Publish $Next '0.1.9999998' $private

$tx = @{ Method = 'Post'; ContentType = 'application/json'; Headers = @{ Authorization = "Bearer $admin"; 'X-Operator' = 'test' } }
Invoke-RestMethod "$url/api/tx/request" @tx -Body '{"radio":1}' | Out-Null
Check ((UpdateFrom $public) -match 'transmitting' -and (Version) -eq $first) 'an update waits while a radio transmits'
Invoke-RestMethod "$url/api/tx/emergency-release" @tx -Body '{}' | Out-Null

# Programming: must start as an installed program and keep running.
$gui = Start-Process "$app\radlink-desktop.exe" -ArgumentList '--demo' -WorkingDirectory $app -PassThru
Start-Sleep 5
$alive = -not $gui.HasExited
if ($alive) {
    Check ((UpdateFrom $public) -match 'radlink-desktop.exe is in use' -and -not $gui.HasExited) 'an update waits while the desktop app is open'
    Stop-Process $gui
    $gui.WaitForExit()
}
Check (Test-Path "$env:LOCALAPPDATA\RADLINK\logs\radlink.log") 'the desktop app writes its log to the user profile'
if ($alive) { Write-Host 'ok: the desktop app keeps running' }
else { Write-Host "::warning::the desktop app ended with code $($gui.ExitCode); this machine may have no usable GPU" }

Check ((UpdateFrom $public) -match 'is installed$' -and (Version) -eq '0.1.9999998') 'the update installs itself'
Check ((Get-ScheduledTask $task).Actions[0].Arguments -eq '--update') 'the new version set up its own task'
Check ((Get-Service RadlinkGateway).Status -eq 'Running' -and (Status $admin) -eq 200) 'the gateway runs again with the same token'
Check (-not (Compare-Object $before.Hash (Get-FileHash "$data\tokens", "$data\gateway.toml").Hash)) 'configuration and tokens are still unchanged'

$good = (Get-FileHash "$app\radlink-gateway.exe").Hash
Publish $Broken '0.1.9999999' $private
Check ((UpdateFrom $public) -match '0.1.9999998 is back') 'an update that does not work is undone'
Check ((Version) -eq '0.1.9999998' -and (Get-FileHash "$app\radlink-gateway.exe").Hash -eq $good) 'the previous version is back'
Check ((Get-Service RadlinkGateway).Status -eq 'Running' -and (Status $admin) -eq 200) 'and the gateway runs'
UpdateFrom $public | Out-Null
Check ((Get-Content $log -Tail 1) -match 'failed before') 'a broken update is not tried again at once'

Stop-Service RadlinkGateway
Check ((Run $Setup "$env:TEMP\stopped.log") -eq 0 -and (Get-Service RadlinkGateway).Status -eq 'Stopped') 'an update does not start a gateway that was stopped on purpose'
Stop-Process $web

Check ((Run "$app\unins000.exe" "$env:TEMP\uninstall.log") -eq 0) 'uninstalls'
Check (-not (Get-Service RadlinkGateway -ErrorAction SilentlyContinue)) 'the service is gone'
Check (-not (Test-Path $app)) 'the program files are gone'
Check (-not (Get-ScheduledTask $task -ErrorAction SilentlyContinue)) 'the update task is gone'
Check ((Test-Path "$data\tokens") -and (Test-Path "$data\audit\gateway-audit.jsonl")) 'configuration and audit log are kept'
Remove-Item $data -Recurse -Force
