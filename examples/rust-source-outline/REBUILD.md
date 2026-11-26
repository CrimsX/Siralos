# Windows rebuild recipe

Developer-build repeatability procedure for the reference
`rust-source-outline` component.

Scope: Windows x86-64, Rust 1.97.1, `wasm32-wasip2`, and an offline Cargo
cache. This is a developer build, not a controlled build environment: the
dependency cache, filesystem, host, and process environment remain
developer-controlled. **Controlled build enforcement remains pending.**
Linux and macOS are not covered.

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

## Scope boundary

This establishes **Windows developer-build repeatability under the exercised
inputs**. It does not establish a hermetic dependency source, controlled build
enforcement, a production package format, or Linux/macOS repeatability.
Controlled build enforcement remains pending.
