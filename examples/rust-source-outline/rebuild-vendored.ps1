# Rebuild examples/rust-source-outline from an already-prepared vendor tree.
#
# The source inputs are copied as-is, including local working edits, so Git is
# not consulted. The vendor tree is copied, never modified. The stage directory
# must be new; an existing stage is refused rather than overwritten.

[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$SourceRoot,

    [Parameter(Mandatory = $true)]
    [string]$VendorDirectory,

    [Parameter(Mandatory = $true)]
    [string]$StageRoot
)

$ErrorActionPreference = "Stop"

$toolchain = "1.97.1-x86_64-pc-windows-gnu"
$target = "wasm32-wasip2"
$artifactName = "siralos_rust_source_outline.wasm"

function Get-FullPath([string]$Path) {
    $full = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Path)
    if ($full.Length -gt 3) {
        $full = $full.TrimEnd(
            [System.IO.Path]::DirectorySeparatorChar,
            [System.IO.Path]::AltDirectorySeparatorChar
        )
    }
    return $full
}

$source = Get-FullPath $SourceRoot
$vendor = Get-FullPath $VendorDirectory
$stage = Get-FullPath $StageRoot

foreach ($required in @(
    (Join-Path $source "Cargo.toml"),
    (Join-Path $source "Cargo.lock"),
    (Join-Path $source "src"),
    (Join-Path $source "wit")
)) {
    if (-not (Test-Path -LiteralPath $required)) {
        throw "Missing source input: $required"
    }
}

if (-not (Test-Path -LiteralPath $vendor -PathType Container)) {
    throw "Vendor directory not found: $vendor"
}

if (Test-Path -LiteralPath $stage) {
    throw "Stage directory already exists; choose a fresh path: $stage"
}

$sourcePrefix = $source + [System.IO.Path]::DirectorySeparatorChar
$vendorPrefix = $vendor + [System.IO.Path]::DirectorySeparatorChar
if ($stage.StartsWith($sourcePrefix, [System.StringComparison]::OrdinalIgnoreCase) -or
    $stage.StartsWith($vendorPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
    throw "Stage directory must be outside the source and vendor inputs: $stage"
}

New-Item -ItemType Directory -Path $stage -ErrorAction Stop | Out-Null

foreach ($input in "Cargo.toml", "Cargo.lock") {
    Copy-Item -LiteralPath (Join-Path $source $input) -Destination $stage -ErrorAction Stop
}
foreach ($input in "src", "wit") {
    Copy-Item -LiteralPath (Join-Path $source $input) -Destination $stage -Recurse -ErrorAction Stop
}
Copy-Item -LiteralPath $vendor -Destination (Join-Path $stage "vendor") -Recurse -ErrorAction Stop

$cargoDirectory = Join-Path $stage ".cargo"
$cargoHome = Join-Path $stage "cargo-home"
$targetDirectory = Join-Path $stage "target"
New-Item -ItemType Directory -Path $cargoDirectory, $cargoHome, $targetDirectory `
    -ErrorAction Stop | Out-Null

$cargoConfig = @"
[source.crates-io]
replace-with = "vendored-sources"

[source.vendored-sources]
directory = "vendor"

[net]
offline = true
"@
Set-Content -LiteralPath (Join-Path $cargoDirectory "config.toml") -Value $cargoConfig -Encoding ASCII

if ((Get-ChildItem -LiteralPath $cargoHome -Force | Measure-Object).Count -ne 0) {
    throw "Stage Cargo home is not empty: $cargoHome"
}

$oldCargoHome = $env:CARGO_HOME
$oldCargoNetOffline = $env:CARGO_NET_OFFLINE
$oldRustFlags = $env:RUSTFLAGS
$oldEncodedRustFlags = $env:CARGO_ENCODED_RUSTFLAGS
try {
    $env:CARGO_HOME = $cargoHome
    $env:CARGO_NET_OFFLINE = "true"
    $env:RUSTFLAGS = $null
    # One encoded flag keeps a stage path containing spaces intact.
    $env:CARGO_ENCODED_RUSTFLAGS = "--remap-path-prefix=$stage=/build"

    Push-Location $stage
    try {
        & rustup run $toolchain cargo build `
            --locked --offline --release --target $target `
            --manifest-path (Join-Path $stage "Cargo.toml") `
            --target-dir $targetDirectory
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build failed with exit code $LASTEXITCODE"
        }
    }
    finally {
        Pop-Location
    }
}
finally {
    $env:CARGO_HOME = $oldCargoHome
    $env:CARGO_NET_OFFLINE = $oldCargoNetOffline
    $env:RUSTFLAGS = $oldRustFlags
    $env:CARGO_ENCODED_RUSTFLAGS = $oldEncodedRustFlags
}

$artifact = Join-Path $targetDirectory "$target\release\$artifactName"
if (-not (Test-Path -LiteralPath $artifact -PathType Leaf)) {
    throw "Build did not produce the expected artifact: $artifact"
}

$hash = (Get-FileHash -LiteralPath $artifact -Algorithm SHA256).Hash.ToLowerInvariant()
Write-Output "stage=$stage"
Write-Output "artifact=$artifact"
Write-Output "sha256=$hash"
