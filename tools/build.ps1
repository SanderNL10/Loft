# Tests the code and builds the portable exes. They land next to Build.bat, and in dist\ with their checksums for a release.
param([ValidateSet('', 'x64', 'arm64', 'both', 'clean')][string]$Mode = '', [switch]$SkipTests)
$ErrorActionPreference = 'Stop'
$env:PSModulePath = [Environment]::GetEnvironmentVariable('PSModulePath', 'Machine')
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$root = Split-Path $PSScriptRoot
Set-Location $root
$e = [char]27
$version = (Select-String Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$isArm = $env:PROCESSOR_ARCHITECTURE -eq 'ARM64' -or $env:PROCESSOR_ARCHITEW6432 -eq 'ARM64'
$asked = -not $Mode

function Center([string]$Text, [string]$Style = '0') {
    $width = try { [Math]::Max(72, $Host.UI.RawUI.WindowSize.Width) } catch { 100 }
    Write-Host ((' ' * [Math]::Max(0, [int](($width - $Text.Length) / 2))) + "$e[${Style}m$Text$e[0m")
}
function Step([string]$Text) { Write-Host "$e[1;97m[STEP]$e[0m $Text" }
function Done([string]$Text) { Write-Host "$e[1;92m[OK]$e[0m   $Text" }
function Finish([int]$Code) {
    # Started with a double click, the window would close before anything can be read.
    if ($asked -and -not [Console]::IsInputRedirected) { Read-Host 'Press Enter to close' | Out-Null }
    exit $Code
}

$art = @(
    '██╗      ██████╗ ███████╗████████╗',
    '██║     ██╔═══██╗██╔════╝╚══██╔══╝',
    '██║     ██║   ██║█████╗     ██║   ',
    '██║     ██║   ██║██╔══╝     ██║   ',
    '███████╗╚██████╔╝██║        ██║   ',
    '╚══════╝ ╚═════╝ ╚═╝        ╚═╝   ')
$greys = 255, 253, 251, 249, 246, 243
$rule = '═' * 62
Write-Host ''
Center $rule '38;5;240'
Write-Host ''
for ($i = 0; $i -lt $art.Length; $i++) { Center $art[$i] "1;38;5;$($greys[$i])" }
Write-Host ''
Center "Loft $version  •  Windows 10/11  •  x64 + ARM64" '1;97'
Center $rule '38;5;240'
Write-Host ''

if ($asked) {
    if ([Console]::IsInputRedirected) {
        $Mode = 'both'
    } else {
        $here = ' (this PC)'
        Center "1) x64$(if (-not $isArm) { $here })"
        Center "2) ARM64$(if ($isArm) { $here })"
        Center '3) Both'
        Center '4) Clean the build cache'
        Write-Host ''
        $Mode = @{ '1' = 'x64'; '2' = 'arm64'; '3' = 'both'; '4' = 'clean' }[(Read-Host 'Choose 1 to 4').Trim()]
        if (-not $Mode) { Write-Host "$e[1;91m[FAIL]$e[0m That is not one of the choices."; Finish 2 }
    }
}

try {
    if ($Mode -eq 'clean') {
        foreach ($d in 'target', 'target-arm64') { if (Test-Path $d) { Remove-Item $d -Recurse -Force } }
        Done 'Build cache removed.'
        Finish 0
    }
    $clock = [Diagnostics.Stopwatch]::StartNew()

    if ($SkipTests) {
        Write-Host "$e[90m[SKIP]$e[0m Tests"
    } else {
        Step 'Running the tests'
        cargo test --release --workspace
        if ($LASTEXITCODE -ne 0) { throw 'The tests failed.' }
    }

    # Keeps private build paths out of the exes. This variable replaces the flags in .cargo\config.toml, so they are repeated.
    # The unit separator lets a user folder contain spaces.
    $env:CARGO_ENCODED_RUSTFLAGS = @('-C', 'target-feature=+crt-static', '-C', 'link-arg=/OPT:REF', '-C', 'link-arg=/OPT:ICF',
        "--remap-path-prefix=$env:USERPROFILE=~") -join [char]0x1f

    $builds = @(
        @{ Mode = 'x64'; Target = 'x86_64-pc-windows-msvc'; Dir = 'target'; Out = 'Loft.exe' },
        @{ Mode = 'arm64'; Target = 'aarch64-pc-windows-msvc'; Dir = 'target-arm64'; Out = 'Loft-arm64.exe' }
    ) | Where-Object { $Mode -in 'both', $_.Mode }
    foreach ($b in $builds) {
        rustup -q target add $b.Target
        if ($LASTEXITCODE -ne 0) { throw "The $($b.Mode) toolchain could not be added." }
    }
    Step "Building $(($builds | ForEach-Object { $_.Out }) -join ' and ')"
    # Side by side, each with a target folder of its own.
    foreach ($b in $builds) {
        $b.Run = Start-Process cargo -NoNewWindow -PassThru -ArgumentList @(
            'build', '--quiet', '--profile', 'dist', '-p', 'loft', '--target', $b.Target, '--target-dir', $b.Dir)
        # Without this the exit code is lost.
        $null = $b.Run.Handle
    }
    foreach ($b in $builds) { $b.Run.WaitForExit() }
    foreach ($b in $builds) { if ($b.Run.ExitCode -ne 0) { throw "The $($b.Mode) build failed." } }

    New-Item -ItemType Directory -Force dist | Out-Null
    foreach ($b in $builds) {
        $built = "$($b.Dir)\$($b.Target)\dist\Loft.exe"
        Copy-Item $built "dist\$($b.Out)" -Force
        try { Copy-Item $built $b.Out -Force } catch { throw "$($b.Out) is in use. Close Loft and build again." }
    }
    $lines = Get-ChildItem dist -Filter 'Loft*.exe' | Sort-Object Name | ForEach-Object {
        '{0}  {1}' -f (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower(), $_.Name
    }
    [IO.File]::WriteAllLines("$root\dist\SHA256SUMS.txt", [string[]]$lines, [Text.Encoding]::ASCII)

    Write-Host ''
    foreach ($b in $builds) { Done ('{0}  {1:N1} MB' -f "$root\$($b.Out)", ((Get-Item $b.Out).Length / 1MB)) }
    Done ('Finished in {0:N0} seconds. The cache is kept for the next build.' -f $clock.Elapsed.TotalSeconds)
} catch {
    Write-Host ''
    Write-Host "$e[1;91m[FAIL]$e[0m $_"
    Finish 1
}
Finish 0
