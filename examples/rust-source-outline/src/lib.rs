//! Standalone parser for the Rust source outline reference plugin.
//!
//! The parser accepts source text only. It performs no filesystem,
//! network, or process access, so a future Module host can supply the
//! bytes and the plugin can return bounded declaration metadata.

// The parser itself is safe Rust. The generated wasm32 guest shim emitted by
// wit-bindgen contains its own unsafe export machinery, so the crate cannot
// forbid the lint at crate scope without rejecting the generated interface.

use syn::Item;

/// Maximum accepted source-text size in bytes.
pub const MAX_INPUT_BYTES: usize = 128 * 1024;

/// Maximum number of declarations returned in one outline.
pub const MAX_DECLARATIONS: usize = 128;

/// The kind of one top-level Rust declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeclarationKind {
    /// A function declaration.
    Function,
    /// A struct declaration.
    Struct,
    /// An enum declaration.
    Enum,
    /// A trait declaration.
    Trait,
    /// A trait alias declaration.
    TraitAlias,
    /// A type alias declaration.
    TypeAlias,
    /// A constant declaration.
    Const,
    /// A static declaration.
    Static,
    /// A module declaration.
    Module,
    /// A union declaration.
    Union,
    /// A macro declaration or top-level macro invocation.
    Macro,
    /// An extern crate declaration.
    ExternCrate,
}

impl DeclarationKind {
    /// The stable lowercase label for reports and future module results.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Function => "function",
            Self::Struct => "struct",
            Self::Enum => "enum",
            Self::Trait => "trait",
            Self::TraitAlias => "trait_alias",
            Self::TypeAlias => "type_alias",
            Self::Const => "const",
            Self::Static => "static",
            Self::Module => "module",
            Self::Union => "union",
            Self::Macro => "macro",
            Self::ExternCrate => "extern_crate",
        }
    }
}

/// One top-level declaration in source order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declaration {
    /// The declared name.
    pub name: String,
    /// The declaration kind.
    pub kind: DeclarationKind,
}

/// A bounded top-level declaration outline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outline {
    /// Declarations in source order.
    pub declarations: Vec<Declaration>,
    /// More named declarations existed than [`MAX_DECLARATIONS`].
    pub truncated: bool,
}

/// Why an outline could not be produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutlineError {
    /// The source text exceeded [`MAX_INPUT_BYTES`].
    InputTooLarge {
        /// Observed source size in bytes.
        bytes: usize,
        /// Configured maximum in bytes.
        maximum: usize,
    },
    /// The source text was not syntactically valid Rust.
    InvalidRust {
        /// Parser-provided explanation.
        message: String,
    },
}

impl std::fmt::Display for OutlineError {
    fn fmt(
        &self,
        formatter: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        match self {
            Self::InputTooLarge { bytes, maximum } => write!(
                formatter,
                "Rust source is {bytes} bytes; the limit is {maximum} bytes"
            ),
            Self::InvalidRust { message } => {
                write!(formatter, "invalid Rust source: {message}")
            }
        }
    }
}

impl std::error::Error for OutlineError {}

/// Parse source text and return its top-level declarations in source order.
///
/// The function never reads files: callers pass the complete source text.
/// Input is bounded before parsing, output is bounded while collecting, and
/// `truncated` is set exactly when a named declaration was omitted.
///
/// # Errors
///
/// Returns [`OutlineError::InputTooLarge`] when the source exceeds
/// [`MAX_INPUT_BYTES`], and [`OutlineError::InvalidRust`] when `syn` cannot
/// parse the source.
pub fn outline(source: &str) -> Result<Outline, OutlineError> {
    if source.len() > MAX_INPUT_BYTES {
        return Err(OutlineError::InputTooLarge {
            bytes: source.len(),
            maximum: MAX_INPUT_BYTES,
        });
    }
    let file = syn::parse_file(source).map_err(|error| {
        OutlineError::InvalidRust { message: error.to_string() }
    })?;
    let mut declarations = Vec::new();
    let mut truncated = false;
    for item in file.items {
        let Some((name, kind)) = classify(&item) else {
            continue;
        };
        if declarations.len() == MAX_DECLARATIONS {
            truncated = true;
            break;
        }
        declarations.push(Declaration { name, kind });
    }
    Ok(Outline { declarations, truncated })
}

/// Classify one top-level item when it has a single declaration name.
fn classify(item: &Item) -> Option<(String, DeclarationKind)> {
    let (ident, kind) = match item {
        Item::Const(item) => (&item.ident, DeclarationKind::Const),
        Item::Enum(item) => (&item.ident, DeclarationKind::Enum),
        Item::ExternCrate(item) => (&item.ident, DeclarationKind::ExternCrate),
        Item::Fn(item) => (&item.sig.ident, DeclarationKind::Function),
        Item::Mod(item) => (&item.ident, DeclarationKind::Module),
        Item::Static(item) => (&item.ident, DeclarationKind::Static),
        Item::Struct(item) => (&item.ident, DeclarationKind::Struct),
        Item::Trait(item) => (&item.ident, DeclarationKind::Trait),
        Item::TraitAlias(item) => (&item.ident, DeclarationKind::TraitAlias),
        Item::Type(item) => (&item.ident, DeclarationKind::TypeAlias),
        Item::Union(item) => (&item.ident, DeclarationKind::Union),
        Item::Macro(item) => {
            // Only a named `macro_rules!` definition declares a name.
            // Invocations such as `include!(...)` have no identifier of
            // their own and must not crowd out real declarations.
            let ident = item.ident.clone()?;
            return Some((ident.to_string(), DeclarationKind::Macro));
        }
        _ => return None,
    };
    Some((ident.to_string(), kind))
}

#[cfg(target_arch = "wasm32")]
#[allow(unsafe_code)]
mod component {
    wit_bindgen::generate!({
        path: "wit/rust-source-outline.wit",
        world: "siralos-rust-source-outline",
    });

    use super::{DeclarationKind as ParserKind, OutlineError as ParserError};
    use exports::siralos::rust_source_outline::outline::{
        Declaration, DeclarationKind, Guest, OutlineError, OutlineResult,
        OutlineSuccess,
    };

    struct Component;

    impl Guest for Component {
        fn outline(source: String) -> OutlineResult {
            match super::outline(&source) {
                Ok(outline) => OutlineResult::Success(OutlineSuccess {
                    declarations: outline
                        .declarations
                        .into_iter()
                        .map(|entry| Declaration {
                            name: entry.name,
                            kind: map_kind(entry.kind),
                        })
                        .collect(),
                    truncated: outline.truncated,
                }),
                Err(ParserError::InputTooLarge { bytes, maximum }) => {
                    OutlineResult::Failure(OutlineError::InputTooLarge((
                        bytes as u64,
                        maximum as u64,
                    )))
                }
                Err(ParserError::InvalidRust { message }) => {
                    OutlineResult::Failure(OutlineError::InvalidRust(message))
                }
            }
        }
    }

    fn map_kind(kind: ParserKind) -> DeclarationKind {
        match kind {
            ParserKind::Function => DeclarationKind::Function,
            ParserKind::Struct => DeclarationKind::Struct,
            ParserKind::Enum => DeclarationKind::EnumDecl,
            ParserKind::Trait => DeclarationKind::Trait,
            ParserKind::TraitAlias => DeclarationKind::TraitAlias,
            ParserKind::TypeAlias => DeclarationKind::TypeAlias,
            ParserKind::Const => DeclarationKind::ConstItem,
            ParserKind::Static => DeclarationKind::StaticItem,
            ParserKind::Module => DeclarationKind::Module,
            ParserKind::Union => DeclarationKind::Union,
            ParserKind::Macro => DeclarationKind::Macro,
            ParserKind::ExternCrate => DeclarationKind::ExternCrate,
        }
    }

    export!(Component);
}

#[cfg(test)]
mod tests {
    use super::{
        Declaration, DeclarationKind, MAX_DECLARATIONS, MAX_INPUT_BYTES,
        OutlineError, outline,
    };

    fn declaration(name: &str, kind: DeclarationKind) -> Declaration {
        Declaration { name: name.to_owned(), kind }
    }

    #[test]
    fn small_fixture_preserves_source_order() {
        let source = r#"
            use std::fmt;

            pub struct Alpha;

            fn beta() {}

            pub enum Gamma {
                A,
            }

            const DELTA: u8 = 1;
            type Epsilon = u8;

            mod zeta {
                fn inner() {}
            }

            union Eta {
                a: u8,
            }

            pub trait Theta {}

            macro_rules! iota {
                () => {};
            }

            impl Alpha {
                fn method(&self) {}
            }
        "#;
        let outline = outline(source).expect("fixture parses");
        println!("small fixture: {:?}", outline.declarations);
        assert!(!outline.truncated);
        assert_eq!(
            outline.declarations,
            vec![
                declaration("Alpha", DeclarationKind::Struct),
                declaration("beta", DeclarationKind::Function),
                declaration("Gamma", DeclarationKind::Enum),
                declaration("DELTA", DeclarationKind::Const),
                declaration("Epsilon", DeclarationKind::TypeAlias),
                declaration("zeta", DeclarationKind::Module),
                declaration("Eta", DeclarationKind::Union),
                declaration("Theta", DeclarationKind::Trait),
                declaration("iota", DeclarationKind::Macro),
            ]
        );
    }

    #[test]
    fn real_siralos_source_is_outlined_in_order() {
        let source = include_str!("../../../crates/siralos-core/src/lib.rs");
        let outline = outline(source).expect("core lib parses");
        println!("siralos-core/src/lib.rs: {:?}", outline.declarations);
        assert!(!outline.truncated);
        let names: Vec<&str> = outline
            .declarations
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(
            names,
            vec![
                "composition",
                "context",
                "determinism",
                "doctor",
                "evaluation",
                "evolution",
                "executor",
                "identifier",
                "identity",
                "instructions",
                "js_string",
                "knowledge",
                "language",
                "module",
                "planning",
                "projection",
                "provider",
                "reference",
                "research",
                "runtime",
                "security",
                "skills",
                "task",
                "tool",
                "ui",
                "version",
                "workspace",
            ]
        );
        assert!(
            outline
                .declarations
                .iter()
                .all(|entry| entry.kind == DeclarationKind::Module)
        );
    }

    #[test]
    fn macro_invocations_do_not_crowd_out_a_real_declaration() {
        let mut source = String::new();
        for _ in 0..=MAX_DECLARATIONS {
            source.push_str("include!(\"fixture.rs\");\n");
        }
        source.push_str("fn real() {}\n");
        let outline =
            outline(&source).expect("invocations and function parse");
        assert!(!outline.truncated);
        assert_eq!(
            outline.declarations,
            vec![declaration("real", DeclarationKind::Function)]
        );
    }

    #[test]
    fn malformed_source_reports_a_clear_error() {
        let error = outline("fn broken( {").expect_err("malformed source");
        println!("malformed input: {error}");
        match &error {
            OutlineError::InvalidRust { message } => {
                assert!(!message.is_empty());
                assert!(
                    error.to_string().contains("invalid Rust source:"),
                    "{error}"
                );
            }
            other => panic!("expected InvalidRust, got {other:?}"),
        }
    }

    #[test]
    fn input_over_limit_is_refused_before_parsing() {
        let source = " ".repeat(MAX_INPUT_BYTES + 1);
        let error = outline(&source).expect_err("oversized source");
        assert_eq!(
            error,
            OutlineError::InputTooLarge {
                bytes: MAX_INPUT_BYTES + 1,
                maximum: MAX_INPUT_BYTES,
            }
        );
    }

    #[test]
    fn output_is_capped_at_128_with_truncation() {
        let mut source = String::new();
        for index in 0..=MAX_DECLARATIONS {
            source.push_str(&format!("fn f{index}() {{}}\n"));
        }
        let outline = outline(&source).expect("many functions parse");
        assert!(outline.truncated);
        assert_eq!(outline.declarations.len(), MAX_DECLARATIONS);
        assert_eq!(outline.declarations[0].name, "f0");
        assert_eq!(outline.declarations[127].name, "f127");
    }

    #[test]
    fn exactly_128_declarations_is_not_truncated() {
        let mut source = String::new();
        for index in 0..MAX_DECLARATIONS {
            source.push_str(&format!("fn f{index}() {{}}\n"));
        }
        let outline = outline(&source).expect("exact cap parses");
        assert!(!outline.truncated);
        assert_eq!(outline.declarations.len(), MAX_DECLARATIONS);
    }
}
