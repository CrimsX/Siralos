# Windows rebuild recipe

Developer-build repeatability procedure for the reference
`rust-source-outline` component.

Scope: Windows x86-64, Rust 1.97.1, `wasm32-wasip2`, and an offline Cargo
cache. This is a developer build, not a controlled build environment. The
host, filesystem, and process environment remain developer-controlled. The
ambient recipe uses the local Cargo cache. The vendored variant carries the
locked dependency source with the inputs. **Controlled build enforcement
remains pending.** Linux and macOS are not covered.

## Prerequisites

- Rust 1.97.1 with the `wasm32-wasip2` target installed.
- The locked crates already present in the local Cargo cache. The build uses
  `--offline`, so a missing cached crate fails the recipe instead of reaching
  the network.

The observed run used the Windows GNU host toolchain:

```text
rustup run 1.97.1-x86_64-pc-windows-gnu rustc --version
rustup run 1.97.1-x86_64-pc-windows-gnu cargo --version
```

```text
rustc 1.97.1 (8bab26f4f 2026-07-14)
cargo 1.97.1 (c980f4866 2026-06-30)
```

The command below names that host explicitly. A different 1.97.1 host
installation is a different exercised input and was not tested here.

## Inputs

Stage only these checked-in build inputs for each copy:

- `Cargo.toml`
- `Cargo.lock`
- `src/` (the parser and component shim)
- `wit/` (the example-local WIT package)

The observed run used these input SHA-256 digests, identical in both copies:

| Input                         | SHA-256                                                            |
| ----------------------------- | ------------------------------------------------------------------ |
| `Cargo.toml`                  | `e3020f2a064f5ff6c48f04ec372442921627c7ed3c21587523d6905405c3e991` |
| `Cargo.lock`                  | `50df6fc0b19c3906a53d368b13c10accd97c9ab061cf182ccab47f03a40140d3` |
| `src/lib.rs`                  | `771aa1fcd359cd1211b9f86d6e9974cc3e5262d9ab126ae4e9a92fcd73b59062` |
| `wit/rust-source-outline.wit` | `a134b8b792ad294cfb58705bba40d7c4fd998f5a89373763dce8d7602b336bf9` |

## Procedure

From the repository root, run the following in PowerShell. It creates two
fresh source/target pairs under one temporary root, copies the four inputs,
builds each copy with its manifest and target directory explicit, and compares
the two artifacts.

```powershell
$root = Join-Path $env:TEMP ("siralos-rust-outline-rebuild-" + [guid]::NewGuid().ToString("N"))

foreach ($case in "case-a", "case-b") {
    $source = Join-Path $root "$case\source"
    $target = Join-Path $root "$case\target"
    New-Item -ItemType Directory -Path $source, $target -Force -ErrorAction Stop | Out-Null

    Copy-Item "examples\rust-source-outline\Cargo.toml" "$source" -ErrorAction Stop
    Copy-Item "examples\rust-source-outline\Cargo.lock" "$source" -ErrorAction Stop
    Copy-Item "examples\rust-source-outline\src" "$source" -Recurse -ErrorAction Stop
    Copy-Item "examples\rust-source-outline\wit" "$source" -Recurse -ErrorAction Stop

    rustup run 1.97.1-x86_64-pc-windows-gnu cargo build `
        --locked --offline --release --target wasm32-wasip2 `
        --manifest-path "$source\Cargo.toml" `
        --target-dir "$target"
    if ($LASTEXITCODE -ne 0) { throw "build failed for $case" }
}

$artifactA = Join-Path $root "case-a\target\wasm32-wasip2\release\siralos_rust_source_outline.wasm"
$artifactB = Join-Path $root "case-b\target\wasm32-wasip2\release\siralos_rust_source_outline.wasm"
$hashA = (Get-FileHash $artifactA -Algorithm SHA256).Hash.ToLowerInvariant()
$hashB = (Get-FileHash $artifactB -Algorithm SHA256).Hash.ToLowerInvariant()
"case-a $hashA"
"case-b $hashB"
if ($hashA -ne $hashB) { throw "artifact hashes differ" }
```

The ignored adapter test reads a fixed in-tree artifact path. Using the
`$artifactA` produced above in the same PowerShell session, copy one rebuilt
artifact there, verify the copied bytes, and run the test from the repository
root:

```powershell
$dest = "examples\rust-source-outline\target\wasm32-wasip2\release\siralos_rust_source_outline.wasm"
$expected = "6b8953f666861f55ac1820b5d58b5c49677b27b8f06b4bd59716c27881def9ce"
New-Item -ItemType Directory -Force (Split-Path $dest) -ErrorAction Stop | Out-Null
Copy-Item "$artifactA" "$dest" -Force -ErrorAction Stop
$copied = (Get-FileHash "$dest" -Algorithm SHA256).Hash.ToLowerInvariant()
"copied $copied"
if ($copied -ne $expected) { throw "copied artifact digest mismatch" }
cargo test --locked -p siralos-adapters --test rust_source_outline_component -- --ignored --nocapture
```

## Observed result

Both isolated builds exited 0 and produced a byte-identical 889,818-byte
artifact:

| Build  | Artifact SHA-256                                                   |
| ------ | ------------------------------------------------------------------ |
| case-a | `6b8953f666861f55ac1820b5d58b5c49677b27b8f06b4bd59716c27881def9ce` |
| case-b | `6b8953f666861f55ac1820b5d58b5c49677b27b8f06b4bd59716c27881def9ce` |

Both digests equal the artifact digest recorded by the earlier component
proof. The copied artifact passed the ignored component test with
`1 passed; 0 failed`, and the test printed
`artifact_sha256=6b8953f666861f55ac1820b5d58b5c49677b27b8f06b4bd59716c27881def9ce`.
The component returned 23 `Module` declarations in order (`composition`
through `workspace`), returned
`InvalidRust("cannot parse string into token stream")` for `fn broken( {`,
and returned `truncated=true` with 128 declarations (`f0` through `f127`) for
a 129-function fixture.

## Vendored dependency source

The ambient recipe uses the local Cargo cache. This variant carries the locked
dependency source with the package inputs. It uses the pinned host and target
from [Prerequisites](#prerequisites). The one-time `cargo vendor` step needs
the locked crates in the local cache. Each build root then uses only its copied
vendor tree and an initially empty `CARGO_HOME`.

```powershell
$root = Join-Path $env:TEMP ("siralos-rust-outline-vendor-" + [guid]::NewGuid().ToString("N"))
$vendorStage = Join-Path $root "vendor-stage"
New-Item -ItemType Directory -Path $vendorStage -Force | Out-Null
Copy-Item "examples\rust-source-outline\Cargo.toml" $vendorStage
Copy-Item "examples\rust-source-outline\Cargo.lock" $vendorStage
Copy-Item "examples\rust-source-outline\src" $vendorStage -Recurse
Copy-Item "examples\rust-source-outline\wit" $vendorStage -Recurse

Push-Location $vendorStage
try {
    rustup run 1.97.1-x86_64-pc-windows-gnu cargo vendor `
        --versioned-dirs --locked --offline vendor
    if ($LASTEXITCODE -ne 0) { throw "vendor failed" }
}
finally { Pop-Location }

$source = "examples\rust-source-outline"
$vendor = Join-Path $vendorStage "vendor"
& ".\examples\rust-source-outline\rebuild-vendored.ps1" `
    -SourceRoot $source -VendorDirectory $vendor -StageRoot (Join-Path $root "case-a")
& ".\examples\rust-source-outline\rebuild-vendored.ps1" `
    -SourceRoot $source -VendorDirectory $vendor -StageRoot (Join-Path $root "case-b")

fc.exe /b "$root\case-a\target\wasm32-wasip2\release\siralos_rust_source_outline.wasm" `
    "$root\case-b\target\wasm32-wasip2\release\siralos_rust_source_outline.wasm"
```

The helper copies the current `Cargo.toml`, `Cargo.lock`, `src/`, and `wit/`
from `-SourceRoot` without consulting Git, so local working edits travel with
the build. It copies `-VendorDirectory` to `vendor/`, writes a relative
`.cargo/config.toml` source replacement (`directory = "vendor"`, offline), and
refuses an existing `-StageRoot` instead of reusing it. Inside the stage it
creates `cargo-home/` and an explicit `target/`, sets
`CARGO_HOME`, `CARGO_NET_OFFLINE`, and one `CARGO_ENCODED_RUSTFLAGS` remap for
the build only, restores those variables, and prints the Wasm path and SHA-256.
The stage is left in place. Passing the remap as one encoded flag keeps a stage
path containing spaces intact.

The independently checked proof summary verified 36 locked registry crates,
2,535 file digests and no unlisted files. Both roots used the same relative
vendor config and an initially empty `CARGO_HOME`. Both offline locked releases
exited 0 with `/build` source remapping, produced 888,410-byte artifacts with
SHA-256 `bb0e9c62aac8b57816bdcf2a398084b0de79966a657e556ffb8ae74bb78db1a7`,
and `fc.exe /b` reported no differences. A control with the older registry-path
remap reproduced the preserved 889,818-byte known-good artifact
`6b8953f666861f55ac1820b5d58b5c49677b27b8f06b4bd59716c27881def9ce`, so the
portable remap's different digest is expected. The proof summary is
`%TEMP%\siralos-rust-outline-vendor-47f38ba6d7654f5384b64da6ce62ed8e\proof-summary.txt`.

On 2026-11-26 the helper was exercised against that prepared vendor tree and
the checked-in inputs; a fresh stage reproduced the same 888,410-byte artifact
and `bb0e9c62aac8b57816bdcf2a398084b0de79966a657e556ffb8ae74bb78db1a7` digest.
A second fresh stage whose path contained a space built a disposable source copy
with `MAX_DECLARATIONS = 2`; the staged `src/lib.rs` matched the edited input,
the checked-in source and lock digests stayed unchanged, and the artifact digest
changed with the edit.

## Scope boundary

This establishes **Windows developer-build repeatability under the exercised
inputs** and **repeatable Windows offline dependency sourcing from a local
vendor tree**. It does not establish OS-enforced controlled build verification,
whole-host hermeticity, a production package format, or Linux/macOS
repeatability. The current installed artifact and approval stay as-is.
Controlled build enforcement remains pending.
