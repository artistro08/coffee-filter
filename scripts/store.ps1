# Builds the Microsoft Store package: the same app under the Store's identity, unsigned (the
# Store signs it).
#
# Output: app\AppPackages\Store\...\CoffeeFilter_<version>_x64.msix (its path is the last line)
# Used by: .github\workflows\store.yml on every GitHub release, and by hand for a first or
#          manual submission in Partner Center (https://partner.microsoft.com/dashboard).
# Needs: what build.ps1 needs, minus the signing certificate. The Store's identity comes from
#        Partner Center, Coffee Filter > Product identity (Store ID 9MZ4T5BRPCJW).

$ErrorActionPreference = 'Stop'
$root     = Split-Path $PSScriptRoot -Parent
$manifest = "$root\app\Package.appxmanifest"
$out      = "$root\app\AppPackages\Store\"

# The AOT linker finds the C++ tools through vswhere.exe
$env:PATH += ";${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer"

# CMake, NASM, and libclang for BoringSSL
. "$PSScriptRoot\tools.ps1"

# The Store refuses any fourth number but 0
$version = ([xml](Get-Content $manifest)).Package.Identity.Version
if (-not $version.EndsWith('.0')) { throw "a Store package's fourth number is 0 (manifest says $version)" }

# Core
Push-Location "$root\core"
try {
    cargo build --release
    if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
}
finally { Pop-Location }

# Store Identity: swapped into the manifest for this build only, then put back byte for byte
$original = [IO.File]::ReadAllText($manifest)
$store    = $original -replace 'Name="Artistro08\.CoffeeFilter" Publisher="CN=Devin Green"', 'Name="artistro08.CoffeeFilter" Publisher="CN=BF59F607-536B-4252-888F-7B3ED9D56F96"' `
                      -replace '<PublisherDisplayName>[^<]*</PublisherDisplayName>', '<PublisherDisplayName>artistro08</PublisherDisplayName>'
if ($store -eq $original -or $store -notmatch 'CN=BF59F607') { throw 'the manifest identity changed; update store.ps1' }

Push-Location "$root\app"
try {
    [IO.File]::WriteAllText($manifest, $store)
    if (Test-Path $out) { Remove-Item $out -Recurse -Force }
    dotnet publish -c Release -p:AppxPackageSigningEnabled=false -p:PackageCertificateThumbprint= -p:AppxPackageDir=$out
    if ($LASTEXITCODE -ne 0) { throw 'dotnet publish failed' }
}
finally {
    [IO.File]::WriteAllText($manifest, $original)
    Pop-Location
}

$msix = Get-ChildItem $out -Recurse -Filter "CoffeeFilter_${version}_x64.msix" | Select-Object -First 1
if (-not $msix) { throw "no package under $out" }
$msix.FullName
