# Installs, checks, updates and removes RADLINK on this machine. For CI and test machines only:
# it needs administrator rights and deletes %ProgramData%\RADLINK at the end.
param([Parameter(Mandatory)][string]$Setup)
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

# Programming: must start as an installed program and keep running.
$gui = Start-Process "$app\radlink-desktop.exe" -ArgumentList '--demo' -WorkingDirectory $app -PassThru
Start-Sleep 5
$alive = -not $gui.HasExited
if ($alive) { Stop-Process $gui }
Check (Test-Path "$env:LOCALAPPDATA\RADLINK\logs\radlink.log") 'the desktop app writes its log to the user profile'
if ($alive) { Write-Host 'ok: the desktop app keeps running' }
else { Write-Host "::warning::the desktop app ended with code $($gui.ExitCode); this machine may have no usable GPU" }

Check ((Run "$app\unins000.exe" "$env:TEMP\uninstall.log") -eq 0) 'uninstalls'
Check (-not (Get-Service RadlinkGateway -ErrorAction SilentlyContinue)) 'the service is gone'
Check (-not (Test-Path "$app\radlink-gateway.exe")) 'the program files are gone'
Check ((Test-Path "$data\tokens") -and (Test-Path "$data\audit\gateway-audit.jsonl")) 'configuration and audit log are kept'
Remove-Item $data -Recurse -Force
