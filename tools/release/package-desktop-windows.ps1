param(
    [Parameter(Mandatory)] [ValidatePattern('^[0-9]+\.[0-9]+\.[0-9]+$')] [string] $Version,
    [Parameter(Mandatory)] [string] $Payload,
    [Parameter(Mandatory)] [string] $Output
)

$ErrorActionPreference = 'Stop'
$repository = (Resolve-Path "$PSScriptRoot/../..").Path
$payloadPath = (Resolve-Path $Payload).Path
$outPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Output)
New-Item -ItemType Directory -Force (Split-Path $outPath) | Out-Null
$object = Join-Path (Split-Path $outPath) rozi.wixobj

# Rebuilding the same release must keep the same Windows Installer product identity.
$productCode = & python -c 'import sys, uuid; print(uuid.uuid5(uuid.NAMESPACE_URL, "https://github.com/tui-lipan/rozi/windows/msi/" + sys.argv[1]))' $Version
if ($LASTEXITCODE -ne 0) { throw 'Could not derive the Windows Installer product code' }


Copy-Item "$repository/LICENSE", "$repository/THIRD_PARTY_NOTICES.md" $payloadPath
& magick "$repository/assets/logo.png" -define 'icon:auto-resize=256,128,64,48,32,16' "$payloadPath/rozi.ico"
if ($LASTEXITCODE -ne 0) { throw 'Could not generate the Windows icon' }

& "$env:WIX/bin/candle.exe" -nologo -wx -arch x64 "-dVersion=$Version" "-dProductCode=$productCode" "-dPayload=$payloadPath" -out $object "$repository/packaging/desktop/windows/rozi.wxs"
if ($LASTEXITCODE -ne 0) { throw 'WiX could not compile the installer' }
# ICE91 flags per-user directories even when the package requires a per-user install.
& "$env:WIX/bin/light.exe" -nologo -wx -sice:ICE91 -out $outPath $object
if ($LASTEXITCODE -ne 0) { throw 'WiX could not link the installer' }
Remove-Item $object, ([IO.Path]::ChangeExtension($outPath, '.wixpdb'))
