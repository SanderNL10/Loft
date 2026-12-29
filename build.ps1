# Tests the code and builds the portable exes into dist\. See Build.bat for the options.
param([ValidateSet('x64', 'arm64', 'both', 'clean')][string]$Mode = 'both', [switch]$SkipTests)
$ErrorActionPreference = 'Stop'
$env:PSModulePath = [Environment]::GetEnvironmentVariable('PSModulePath', 'Machine')
Set-Location $PSScriptRoot

if ($Mode -eq 'clean') {
    foreach ($d in 'target', 'target-arm64') { if (Test-Path $d) { Remove-Item $d -Recurse -Force } }
    Write-Host '[OK] Build cache removed.'
    exit 0
}

if (-not $SkipTests) {
    cargo test --release --workspace
    if ($LASTEXITCODE -ne 0) { throw 'Tests failed' }
}

# Keeps private build paths out of the exes. This variable replaces the flags in .cargo\config.toml, so they are repeated.
# The unit separator lets a user folder contain spaces.
$sep = [char]0x1f
$env:CARGO_ENCODED_RUSTFLAGS = @('-C', 'target-feature=+crt-static', '-C', 'link-arg=/OPT:REF', '-C', 'link-arg=/OPT:ICF',
    "--remap-path-prefix=$env:USERPROFILE=~") -join $sep

$all = @(
    @{ Mode = 'x64'; Target = 'x86_64-pc-windows-msvc'; Dir = 'target'; Out = 'Loft.exe' },
    @{ Mode = 'arm64'; Target = 'aarch64-pc-windows-msvc'; Dir = 'target-arm64'; Out = 'Loft-arm64.exe' })
New-Item -ItemType Directory -Force dist | Out-Null
foreach ($b in $all | Where-Object { $Mode -in 'both', $_.Mode }) {
    rustup target add $b.Target
    cargo build --profile dist -p loft --target $b.Target --target-dir $b.Dir
    if ($LASTEXITCODE -ne 0) { throw "$($b.Mode) build failed" }
    Copy-Item "$($b.Dir)\$($b.Target)\dist\Loft.exe" "dist\$($b.Out)" -Force
}

$lines = Get-ChildItem dist -Filter 'Loft*.exe' | Sort-Object Name | ForEach-Object {
    Write-Host ('[SIZE] {0}: {1:N1} MB' -f $_.Name, ($_.Length / 1MB))
    '{0}  {1}' -f (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower(), $_.Name
}
[IO.File]::WriteAllLines("$PSScriptRoot\dist\SHA256SUMS.txt", [string[]]$lines, [Text.Encoding]::ASCII)
Write-Host '[OK] dist\ is ready.'
