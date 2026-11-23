//! Developer-only Windows component invocation proof for the reference
//! Rust-source-outline parser.
//!
//! Build the example first, then run this ignored adapter test:
//!
//! ```text
//! cargo build --locked --manifest-path examples/rust-source-outline/Cargo.toml \
//!   --release --target wasm32-wasip2
//! cargo test --locked -p siralos-adapters --test rust_source_outline_component \
//!   -- --ignored --nocapture
//! ```
//!
//! The component is loaded with an empty WASI context and explicit memory and
//! fuel bounds. It receives source text and returns typed declarations, the
//! truncation flag, or a typed error.

#![cfg(all(target_os = "windows", target_arch = "x86_64"))]
#![allow(missing_docs)]

use std::fs;
use std::path::{Path, PathBuf};

use siralos_core::identity::sha256_hex;
use wasmtime::component::{Component, Linker};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder};
use wasmtime_wasi::{
    ResourceTable, WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView,
};

wasmtime::component::bindgen!({
    path: "../../examples/rust-source-outline/wit/rust-source-outline.wit",
    world: "siralos-rust-source-outline",
});

use exports::siralos::rust_source_outline::outline::{
    DeclarationKind, OutlineError, OutlineResult,
};

const MEMORY_LIMIT_BYTES: usize = 64 * 1024 * 1024;
const FUEL_LIMIT: u64 = 100_000_000;

struct State {
    limits: StoreLimits,
    wasi: WasiCtx,
    table: ResourceTable,
}

impl WasiView for State {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView { ctx: &mut self.wasi, table: &mut self.table }
    }
}

fn artifact() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/rust-source-outline/target/wasm32-wasip2")
        .join("release/siralos_rust_source_outline.wasm")
}

#[allow(clippy::too_many_lines)]
fn call_outline(
    store: &mut Store<State>,
    func: &wasmtime::component::TypedFunc<(String,), (OutlineResult,)>,
    source: &str,
) -> OutlineResult {
    store.set_fuel(FUEL_LIMIT).expect("fuel reset");
    func.call(store, (source.to_owned(),)).expect("component call").0
}

#[ignore = "developer-only component proof: build examples/rust-source-outline for wasm32-wasip2 first"]
#[test]
fn rust_source_outline_component_returns_typed_results() {
    let bytes = fs::read(artifact()).unwrap_or_else(|error| {
        panic!(
            "component artifact missing at {}; build the example first: {error}",
            artifact().display()
        )
    });
    eprintln!("artifact_sha256={}", sha256_hex(&bytes));
    let mut config = Config::new();
    config.consume_fuel(true);
    config.wasm_component_model(true);
    let engine = Engine::new(&config).expect("engine");
    let component =
        Component::from_binary(&engine, &bytes).expect("component");
    let mut linker = Linker::new(&engine);
    wasmtime_wasi::p2::add_to_linker_sync(&mut linker).expect("wasi linker");
    let mut store = Store::new(
        &engine,
        State {
            limits: StoreLimitsBuilder::new()
                .memory_size(MEMORY_LIMIT_BYTES)
                .build(),
            wasi: WasiCtxBuilder::new().build(),
            table: ResourceTable::new(),
        },
    );
    store.limiter(|state| &mut state.limits);
    store.set_fuel(FUEL_LIMIT).expect("fuel");
    let instance = linker
        .instantiate(&mut store, &component)
        .expect("component instantiate");
    let (_, interface) = instance
        .get_export(
            &mut store,
            None,
            "siralos:rust-source-outline/outline@0.1.0",
        )
        .expect("outline interface export");
    let (_, outline) = instance
        .get_export(&mut store, Some(&interface), "outline")
        .expect("outline function export");
    let outline = instance
        .get_typed_func::<(String,), (OutlineResult,)>(&mut store, outline)
        .expect("typed outline function");

    let real = include_str!("../../../crates/siralos-core/src/lib.rs");
    let OutlineResult::Success(real_success) =
        call_outline(&mut store, &outline, real)
    else {
        panic!("real source returned an error");
    };
    eprintln!("real source declarations: {:?}", real_success.declarations);
    assert!(!real_success.truncated);
    let names: Vec<&str> = real_success
        .declarations
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(names.first(), Some(&"composition"));
    assert_eq!(names.last(), Some(&"workspace"));
    assert!(
        real_success
            .declarations
            .iter()
            .all(|entry| entry.kind == DeclarationKind::Module),
        "{:?}",
        real_success.declarations
    );

    let OutlineResult::Failure(OutlineError::InvalidRust(message)) =
        call_outline(&mut store, &outline, "fn broken( {")
    else {
        panic!("malformed source did not return InvalidRust");
    };
    eprintln!("malformed source error: {message}");
    assert!(!message.is_empty());

    let mut many = String::new();
    for index in 0..=128 {
        many.push_str(&format!("fn f{index}() {{}}\n"));
    }
    let OutlineResult::Success(truncated) =
        call_outline(&mut store, &outline, &many)
    else {
        panic!("oversized outline returned an error");
    };
    eprintln!(
        "truncated={} count={}",
        truncated.truncated,
        truncated.declarations.len()
    );
    assert!(truncated.truncated);
    assert_eq!(truncated.declarations.len(), 128);
    assert_eq!(truncated.declarations[0].name, "f0");
    assert_eq!(truncated.declarations[127].name, "f127");
}
