# Installs, upgrades and uninstalls the per-user MSI that `cargo xtask release`
# built (#50, D54; Q19 in docs/research/windows-plan.md), on a Windows machine
# with no Jidr installed: the old MSI first, then the new one over it, then
# the new one is removed. It checks the products registered under the MSI's
# UpgradeCode, that no daemon or desktop app of the install outlives an
# upgrade or the uninstall, the user PATH, the Start-menu shortcut, that the
# folder goes and %LOCALAPPDATA%\Jidr stays. msiexec must never need a reboot
# (exit 3010): that means a file of the install was still in use. Logs go to
# .\msi-logs. Run by CI (`Windows x86_64 zip`) and by the release before it
# uploads the MSI.
#
# usage: pwsh packaging/windows/smoke.ps1 -Old <lower-versioned MSI> -New <MSI> -Version <its version>
param(
  [Parameter(Mandatory)] [string] $Old,
  [Parameter(Mandatory)] [string] $New,
  [Parameter(Mandatory)] [string] $Version
)
$ErrorActionPreference = 'Stop'

$logs = (New-Item -ItemType Directory -Force msi-logs).FullName
# msiexec is a GUI program: called bare, PowerShell doesn't wait for it.
function Invoke-Msiexec([string]$what, [string[]]$arguments) {
  $log = Join-Path $logs "$what.log"
  $p = Start-Process msiexec -ArgumentList ($arguments + @('/qn', '/l*v', "`"$log`"")) -Wait -PassThru
  if ($p.ExitCode -eq 3010) { throw "msiexec ($what) needs a reboot (3010): a file of the install was in use; see $log" }
  if ($p.ExitCode -ne 0) { throw "msiexec ($what) exited with $($p.ExitCode); see $log" }
}

$new = (Resolve-Path $New).Path
$old = (Resolve-Path $Old).Path
$upgradeCode = (Select-String -Path (Join-Path $PSScriptRoot 'main.wxs') -Pattern 'UpgradeCode="(\{[0-9A-Fa-f-]+\})"').Matches[0].Groups[1].Value
$folder = Join-Path $env:LOCALAPPDATA 'Programs\Jidr'
$data = Join-Path $env:LOCALAPPDATA 'Jidr'
$shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) 'Jidr.lnk'
$wi = New-Object -ComObject WindowsInstaller.Installer
# The installed products sharing the MSI's UpgradeCode, with their versions.
# A function's output is unrolled: one product comes back as a plain string,
# so callers wrap the call in @(...) to index it.
function Get-JidrProducts {
  $codes = $wi.GetType().InvokeMember('RelatedProducts', 'GetProperty', $null, $wi, @($upgradeCode))
  @(foreach ($code in $codes) {
    $wi.GetType().InvokeMember('ProductInfo', 'GetProperty', $null, $wi, @($code, 'VersionString'))
  })
}
function Get-Installed([string]$name) { @(Get-Process $name -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$folder\*" }) }
function Get-Daemons { Get-Installed 'jidr' }
function Get-Apps { Get-Installed 'jidr-gui' }
# Starts the installed desktop app, whose bridge would restart the daemon
# after the MSI stops it unless the MSI closes the app first. Returns whether
# it stayed up: a runner without a usable display may not keep it, and then
# the close isn't checked.
function Start-App([string]$before) {
  Start-Process "$folder\jidr-gui.exe" | Out-Null
  Start-Sleep -Seconds 5
  if ((Get-Apps).Count -gt 0) { return $true }
  Write-Host "::warning::jidr-gui.exe didn't stay up on this runner; not checking that the $before closes it"
  return $false
}
# The user PATH a new shell gets (HKCU\Environment), not this one's.
function Get-UserPathEntries {
  @(([Environment]::GetEnvironmentVariable('Path', 'User') -split ';') | Where-Object { $_ } | ForEach-Object { $_.TrimEnd('\') })
}

try {
  Invoke-Msiexec install-old @('/i', "`"$old`"")
  if (-not (Test-Path "$folder\jidr.exe")) { throw "the old MSI didn't install $folder\jidr.exe" }
  $products = @(Get-JidrProducts)
  if ($products.Count -ne 1 -or $products[0] -ne '0.0.1') { throw "after the old install: products $($products -join ', ')" }

  # A daemon and the app from the old install: the upgrade must close the
  # app and stop the daemon (Q19). Restart Manager is off, so only Jidr's
  # own actions can.
  & "$folder\jidr.exe" daemon status
  if ((Get-Daemons).Count -eq 0) { throw "no daemon running from $folder" }
  $app = Start-App 'upgrade'
  New-Item -ItemType Directory -Force $data | Out-Null
  Set-Content (Join-Path $data 'msi-smoke.txt') 'kept'

  Invoke-Msiexec upgrade @('/i', "`"$new`"", 'MSIRESTARTMANAGERCONTROL=Disable')
  $products = @(Get-JidrProducts)
  if ($products.Count -ne 1 -or $products[0] -ne $Version) { throw "after the upgrade: products $($products -join ', '), expected only $Version" }
  if ($app -and (Get-Apps).Count -ne 0) { throw "the upgrade left the old desktop app running" }
  if ((Get-Daemons).Count -ne 0) { throw "the upgrade left the old daemon running" }

  $entries = @(Get-UserPathEntries | Where-Object { $_ -ieq $folder })
  if ($entries.Count -ne 1) { throw "the user PATH has $folder $($entries.Count) times" }
  $env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' + [Environment]::GetEnvironmentVariable('Path', 'User')
  $found = (Get-Command jidr.exe).Source
  if ((Split-Path $found) -ine $folder) { throw "jidr.exe on a new PATH is $found" }
  $out = & pwsh -NoProfile -Command 'jidr --version'
  if ($LASTEXITCODE -ne 0 -or "$out" -notlike "*$Version*") { throw "jidr --version printed '$out', expected $Version" }

  if (-not (Test-Path $shortcut)) { throw "no Start-menu shortcut at $shortcut" }
  $target = (New-Object -ComObject WScript.Shell).CreateShortcut($shortcut).TargetPath
  if ($target -ine "$folder\jidr-gui.exe") { throw "the shortcut points to $target" }

  & "$folder\jidr.exe" daemon status
  if ((Get-Daemons).Count -eq 0) { throw "no daemon running from $folder" }
  $app = Start-App 'uninstall'
  Invoke-Msiexec uninstall @('/x', "`"$new`"", 'MSIRESTARTMANAGERCONTROL=Disable')
  if ($app -and (Get-Apps).Count -ne 0) { throw "the uninstall left the desktop app running" }
  if ((Get-Daemons).Count -ne 0) { throw "the uninstall left the daemon running" }
  if (Test-Path $folder) { throw "the uninstall left $folder" }
  if (Test-Path $shortcut) { throw "the uninstall left $shortcut" }
  if (@(Get-JidrProducts).Count -ne 0) { throw "the uninstall left a product registered" }
  if (@(Get-UserPathEntries | Where-Object { $_ -ieq $folder }).Count -ne 0) { throw "the uninstall left $folder on the user PATH" }
  if (-not (Test-Path (Join-Path $data 'msi-smoke.txt'))) { throw "the uninstall removed $data" }
  "MSI ok: install, upgrade to $Version, PATH, shortcut, uninstall; $data kept"
} finally {
  Get-Apps | Stop-Process -Force -ErrorAction SilentlyContinue
  Get-Daemons | Stop-Process -Force -ErrorAction SilentlyContinue
}
