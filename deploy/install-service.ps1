#Requires -RunAsAdministrator
param([Parameter(Mandatory=$true)][string]$Config)
$ErrorActionPreference = 'Stop'
$exe = (Resolve-Path (Join-Path $PSScriptRoot '..\mysql-watch.exe')).Path
$cfg = (Resolve-Path $Config).Path
& $exe --config $cfg check-config
if ($LASTEXITCODE -ne 0) { throw 'Invalid mysql-watch configuration' }
if (Get-Service -Name MySQLWatch -ErrorAction SilentlyContinue) { throw 'MySQLWatch already exists' }
$bin = '"{0}" --config "{1}" service' -f $exe, $cfg
$svc = Invoke-CimMethod -ClassName Win32_Service -MethodName Create -Arguments @{
    Name='MySQLWatch'
    DisplayName='MySQL Watch'
    PathName=$bin
    ServiceType=[byte]16
    ErrorControl=[byte]1
    StartMode='Manual'
    StartName='NT AUTHORITY\LocalService'
}
if ($svc.ReturnValue -ne 0) { throw "Create failed: $($svc.ReturnValue)" }
Write-Output 'Installed, stopped. Configure service-only credentials and directory ACLs before starting.'
