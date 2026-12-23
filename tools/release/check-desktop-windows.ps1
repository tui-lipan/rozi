param(
    [Parameter(Mandatory)] [string] $Installer,
    [Parameter(Mandatory)] [string] $Payload,
    [Parameter(Mandatory)] [string] $Version
)

$ErrorActionPreference = 'Stop'
$installerPath = (Resolve-Path $Installer).Path
$scratch = Join-Path $env:RUNNER_TEMP ("rozi-msi-" + [Guid]::NewGuid().ToString('N'))
$older = Join-Path $scratch 'older.msi'
$installDir = Join-Path $env:LOCALAPPDATA 'rozi-desktop'
$binDir = Join-Path $installDir 'bin'
$seedDir = Join-Path $installDir 'seed'
$startMenu = [Environment]::GetFolderPath('Programs')
$shortcut = Join-Path $startMenu 'rozi.lnk'
$windowsInstaller = New-Object -ComObject WindowsInstaller.Installer
$upgradeCode = '{2DE915F9-CFF8-4F60-BCC9-DA3689AF35C7}'
$perUserUnmanaged = 2

function Invoke-Msi($Action, $Path, $LogName, $AllowedCodes = @(0)) {
    $log = Join-Path $scratch "$LogName.log"
    $process = Start-Process msiexec.exe -ArgumentList "$Action `"$Path`" /qn /norestart /l*v `"$log`"" -Wait -PassThru
    if ($process.ExitCode -notin $AllowedCodes) {
        # The final property dump can push the failing action out of the log tail.
        $failure = Select-String -LiteralPath $log -Pattern 'Return value 3' -Context 20,0 -ErrorAction Continue |
            Select-Object -First 1
        if ($failure) {
            $failure.Context.PreContext
            $failure.Line
        } else {
            Get-Content $log -Tail 100 -ErrorAction Continue
        }
        throw "Windows Installer exited with code $($process.ExitCode) during $LogName"
    }
}

function Get-InstalledRozi {
    foreach ($productCode in $windowsInstaller.RelatedProducts($upgradeCode)) {
        foreach ($product in $windowsInstaller.ProductsEx($productCode, '', $perUserUnmanaged)) {
            [pscustomobject]@{
                Code = $productCode
                Version = $product.InstallProperty('VersionString')
            }
        }
    }
}

# relswap refuses to adopt an install whose root or bin/ is not private to this user.
function Assert-PrivateDirectory($Path) {
    $user = [Security.Principal.WindowsIdentity]::GetCurrent().User
    $acl = Get-Acl -LiteralPath $Path
    $rules = @($acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]))
    $inherit = [Security.AccessControl.InheritanceFlags]'ContainerInherit, ObjectInherit'
    if (-not $acl.AreAccessRulesProtected -or $rules.Count -ne 1 -or
        $acl.GetOwner([Security.Principal.SecurityIdentifier]) -ne $user -or
        $rules[0].IdentityReference -ne $user -or
        $rules[0].AccessControlType -ne 'Allow' -or
        $rules[0].FileSystemRights -ne 'FullControl' -or
        ($rules[0].InheritanceFlags -band $inherit) -ne $inherit) {
        throw "$Path is not private to the installing user: $($acl.Sddl)"
    }
}

if ((Test-Path $installDir) -or (Test-Path $shortcut) -or @(Get-InstalledRozi).Count) {
    throw 'The installer smoke test needs a fresh Windows user account'
}

try {
    $olderPayload = Join-Path $scratch 'older-payload'
    New-Item -ItemType Directory -Force $scratch, $olderPayload | Out-Null
    Get-ChildItem -LiteralPath $Payload | Copy-Item -Destination $olderPayload -Recurse
    foreach ($name in 'rozi.exe', 'rozi-desktop.exe') {
        [IO.File]::AppendAllText((Join-Path $olderPayload $name), "`nold MSI smoke payload")
    }

    tools/release/package-desktop-windows.ps1 -Version '0.0.0' -Payload $olderPayload -Output $older
    Invoke-Msi '/i' $older 'install-older'
    foreach ($name in 'rozi.exe', 'rozi-desktop.exe') {
        $installedHash = (Get-FileHash (Join-Path $seedDir $name)).Hash
        $expectedHash = (Get-FileHash (Join-Path $Payload $name)).Hash
        if ($installedHash -eq $expectedHash) {
            throw "The older MSI payload is not distinguishable for $name"
        }
    }
    $installed = @(Get-InstalledRozi)
    if ($installed.Count -ne 1 -or $installed[0].Version -cne '0.0.0') {
        throw 'The older MSI did not register a per-user installation'
    }

    Invoke-Msi '/i' $installerPath 'upgrade'
    $installed = @(Get-InstalledRozi)
    if ($installed.Count -ne 1 -or $installed[0].Version -cne $Version) {
        throw 'The upgrade did not replace the per-user installation'
    }
    if ((Get-FileHash (Join-Path $binDir 'rozi-desktop.exe')).Hash -ne
        (Get-FileHash (Join-Path $Payload 'rozi-desktop-launcher.exe')).Hash) {
        throw 'Wrong installed bytes for bin/rozi-desktop.exe launcher'
    }
    foreach ($name in 'rozi.exe', 'rozi-desktop.exe', 'conpty.dll', 'OpenConsole.exe') {
        $installedHash = (Get-FileHash (Join-Path $seedDir $name)).Hash
        $expectedHash = (Get-FileHash (Join-Path $Payload $name)).Hash
        if ($installedHash -ne $expectedHash) { throw "Wrong installed bytes for seed/$name" }
    }
    if ([IO.File]::ReadAllText((Join-Path $seedDir 'version')) -cne $Version) {
        throw 'Seed version marker does not match installed version'
    }
    if ((& "$binDir/rozi-desktop.exe" --version | Select-Object -First 1) -cne "rozi $Version") {
        throw 'The installed desktop launcher could not execute the seeded payload'
    }
    if ((& "$seedDir/rozi.exe" --version | Select-Object -First 1) -cne "rozi $Version") {
        throw 'The installed CLI could not report its version'
    }

    Assert-PrivateDirectory $installDir
    Assert-PrivateDirectory $binDir

    # A repair restores a deleted payload file and keeps the directories private.
    Remove-Item (Join-Path $seedDir 'rozi-desktop.exe')
    Invoke-Msi '/fa' $installerPath 'repair'
    if ((Get-FileHash (Join-Path $seedDir 'rozi-desktop.exe')).Hash -ne
        (Get-FileHash (Join-Path $Payload 'rozi-desktop.exe')).Hash) {
        throw 'Repair did not restore seed/rozi-desktop.exe'
    }
    Assert-PrivateDirectory $installDir
    Assert-PrivateDirectory $binDir

    $shell = New-Object -ComObject Shell.Application
    $link = $shell.NameSpace($startMenu).ParseName('rozi.lnk')
    if ($link.ExtendedProperty('System.AppUserModel.ID') -cne 'dev.tui_lipan.rozi' -or
        $link.GetLink.Path -ne (Join-Path $binDir 'rozi-desktop.exe')) {
        throw 'The installed Start shortcut does not identify the desktop launcher'
    }

    Invoke-Msi '/x' $installerPath 'uninstall'
    if ((Test-Path $installDir) -or (Test-Path $shortcut) -or @(Get-InstalledRozi).Count) {
        throw 'Uninstall left files, a shortcut, or a registered product'
    }
} finally {
    foreach ($installed in (Get-InstalledRozi)) {
        Invoke-Msi '/x' $installed.Code 'cleanup' @(0, 1605)
    }
    Remove-Item $scratch -Recurse -Force
}
