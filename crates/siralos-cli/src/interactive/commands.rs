//! The slash-command vocabulary the interactive frontend owns and
//! dispatches: parsing, the dispatch catalog, and its rendering.

/// One parsed slash-command line: the shared vocabulary both loops
/// dispatch on (T4 consolidation — one match, two writers).
///
/// The stdio loop renders through `writer`; the TUI loop renders through
/// the `TuiSink`. The parse is identical; only the sink differs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SlashCommand<'a> {
    /// `/context` — no arguments.
    Context,
    /// `/tools` — no arguments.
    Tools,
    /// `/cost` — no arguments: this session's provider-reported token use.
    Cost,
    /// `/modules` - no arguments.
    Modules,
    /// `/rebuild` - re-read and apply declarative module declarations.
    Rebuild,
    /// `/self-rebuild` - build this Siralos, then close the session and open
    /// the result (or the last generation on failure) in the same terminal.
    /// TUI only; refused while a turn is active.
    SelfRebuild,
    /// `/permissions` — revisit workspace Read choices in the interactive
    /// Windows `--permissions` session.
    Permissions,
    /// `/new` — clear the current conversation and switch to a new thread
    /// (unscoped TUI/stdio sessions).
    New,
    /// `/exit` - no arguments.
    Exit,
    /// `/provider` - display-only (U7).
    Provider,
    /// `/provider remove` — remove the configured provider (confirmed).
    ProviderRemove,
    /// `/model` with optional model id (`None` = bare command).
    /// Bare `/model` shows the applied model (U7); `/model <id>` switches
    /// the live session model and persists it to the trusted user configuration.
    Model(Option<&'a str>),
    /// `/models` — list provider models (I6, blocking GET).
    Models,
    /// `/reload` — re-read configuration and report what WOULD change (safe half:
    /// never mutates live state; a later chunk does the swap).
    Reload,
    /// `/mouse` — flip TUI mouse capture (TUI) / honesty line (stdio).
    Mouse,
    /// `/ui-list` — list UI panel components (ADR 0039).
    UiList,
    /// `/ui-add` — add a UI panel component (TUI form; stdio prints usage).
    UiAdd,
    /// `/ui-edit` with optional component id (`None` = bare command).
    UiEdit(Option<&'a str>),
    /// `/ui-remove` with optional component id (`None` = bare command).
    UiRemove(Option<&'a str>),
    /// `/ui-preview` with optional component id (`None` = bare command).
    UiPreview(Option<&'a str>),
    /// `/undo` with optional checkpoint id (`None` = bare command:
    /// list restorable checkpoints).
    Undo(Option<&'a str>),
    /// `/undo --last` — restore the most recent restorable checkpoint.
    UndoLast,
    /// `/evolve` — display-only (U8).
    Evolve,
    /// `/skill <name> <task>` — load one approved selected skill body for
    /// this turn, with the task kept separate from the guidance.
    Skill {
        /// Skill name selected by the workspace document.
        name: &'a str,
        /// The user's task for the requested turn.
        task: &'a str,
    },
    /// `/skill` or `/skill <name>` without a task.
    SkillUsage,
    /// Anything else: a prompt for the application.
    Prompt(&'a str),
}

/// Ordered catalog over the SAME `SlashCommand` vocabulary (I2/I6/I7).
///
/// This is the SINGLE vocabulary source the palette and unknown-command
/// honesty derive from — no parallel list. Order is pinned.
#[must_use]
pub fn slash_command_catalog() -> Vec<(&'static str, &'static str)> {
    vec![
        ("/context", "Show context projection"),
        ("/tools", "List available tools"),
        ("/cost", "Show this session's provider-reported token usage"),
        ("/modules", "List declared modules"),
        ("/rebuild", "Apply declared modules"),
        ("/self-rebuild", "Rebuild Siralos and reopen this terminal session"),
        ("/permissions", "Change workspace Read rules"),
        ("/new", "Start a new conversation"),
        ("/provider", "Show applied provider"),
        ("/provider remove", "Remove configured provider"),
        ("/model", "Show applied model"),
        ("/model <id>", "Switch applied model"),
        ("/models", "List available models"),
        ("/reload", "Re-read configuration and report what would change"),
        ("/mouse", "Toggle mouse capture (wheel scroll / text select)"),
        ("/ui-list", "List UI panel components"),
        ("/ui-add", "Add a UI panel component"),
        ("/ui-edit", "Edit a UI panel component"),
        ("/ui-remove", "Remove a UI panel component"),
        ("/ui-preview", "Preview a UI panel component"),
        ("/undo", "List restorable checkpoints"),
        ("/undo <id>", "Restore a checkpoint preimage"),
        ("/undo --last", "Restore the most recent restorable checkpoint"),
        ("/evolve", "Show Stage 6 evolution surfaces"),
        ("/skill <name> <task>", "Load one selected skill for this turn"),
        ("/exit", "Exit the session"),
    ]
}

/// Host-generated evolve discovery listing (U8) — four bounded Stage 6 surfaces.
pub(super) fn render_evolve_lines() -> String {
    let mut out = String::new();
    out.push_str("Stage 6 evolution surfaces (bounded, host-gated):\n");
    out.push_str("  corpus — evaluation corpus & baselines\n");
    out.push_str(
        "  workflow — baseline → candidate → evaluation → comparison\n",
    );
    out.push_str("  proposal — skill/module/host proposals\n");
    out.push_str("  packaging — release stabilization\n");
    out.push_str("Execution is host-gated (escalation Host-permission per Stage 6 design).\n");
    out
}

/// Parse one trimmed input line into the shared [`SlashCommand`]
/// vocabulary — the SINGLE parser both loops call (T4 consolidation).
///
/// Empty input is the caller's no-op (both loops skip it before parsing);
/// this function maps every other line to exactly one variant.
pub(super) fn parse_slash_command(input: &str) -> SlashCommand<'_> {
    match input {
        "/context" => SlashCommand::Context,
        "/tools" => SlashCommand::Tools,
        "/cost" => SlashCommand::Cost,
        "/modules" => SlashCommand::Modules,
        "/rebuild" => SlashCommand::Rebuild,
        "/self-rebuild" => SlashCommand::SelfRebuild,
        "/permissions" => SlashCommand::Permissions,
        "/new" => SlashCommand::New,
        "/provider" => SlashCommand::Provider,
        "/provider remove" => SlashCommand::ProviderRemove,
        "/mouse" => SlashCommand::Mouse,
        "/ui-list" => SlashCommand::UiList,
        "/ui-add" => SlashCommand::UiAdd,
        "/ui-edit" => SlashCommand::UiEdit(None),
        "/ui-remove" => SlashCommand::UiRemove(None),
        "/ui-preview" => SlashCommand::UiPreview(None),
        "/undo" => SlashCommand::Undo(None),
        "/undo --last" => SlashCommand::UndoLast,
        "/model" => SlashCommand::Model(None),
        "/models" => SlashCommand::Models,
        "/reload" => SlashCommand::Reload,
        "/evolve" => SlashCommand::Evolve,
        "/exit" => SlashCommand::Exit,
        _ => match parse_skill_invocation(input) {
            SkillInvocation::Skill { name, task } => {
                SlashCommand::Skill { name, task }
            }
            SkillInvocation::Incomplete => SlashCommand::SkillUsage,
            SkillInvocation::Ordinary => {
                if input.starts_with("/self-rebuild") {
                    // `/self-rebuild` takes no arguments: anything beyond the
                    // exact form stays an unknown command (honesty gate).
                    SlashCommand::Prompt(input)
                } else if input.starts_with("/rebuild") {
                    // `/rebuild` takes no arguments: anything beyond the exact
                    // form stays an unknown command (honesty gate).
                    SlashCommand::Prompt(input)
                } else if let Some(id) = input.strip_prefix("/ui-edit ") {
                    SlashCommand::UiEdit(Some(id))
                } else if let Some(id) = input.strip_prefix("/ui-remove ") {
                    SlashCommand::UiRemove(Some(id))
                } else if let Some(id) = input.strip_prefix("/ui-preview ") {
                    SlashCommand::UiPreview(Some(id))
                } else if input.starts_with("/undo --last ") {
                    // `--last` takes no arguments: anything beyond the exact
                    // form stays an unknown command (honesty gate), matching
                    // `/models` and `/reload` above.
                    SlashCommand::Prompt(input)
                } else if let Some(id) = input.strip_prefix("/undo ") {
                    SlashCommand::Undo(Some(id))
                } else if input.starts_with("/models") {
                    // `/models` takes no arguments: anything beyond the exact
                    // form stays an unknown command (honesty gate), exactly as
                    // before the `/model <id>` form existed.
                    SlashCommand::Prompt(input)
                } else if input.starts_with("/reload") {
                    // `/reload` takes no arguments: anything beyond the exact
                    // form stays an unknown command (honesty gate), matching
                    // `/models` above.
                    SlashCommand::Prompt(input)
                } else if let Some(id) = input.strip_prefix("/model ") {
                    SlashCommand::Model(Some(id))
                } else {
                    SlashCommand::Prompt(input)
                }
            }
        },
    }
}

/// The one local command the desktop dispatches through the TUI's own
/// grammar: an exact `/ui-preview` line.
///
/// `None` means the line is not that command, so the desktop keeps its
/// existing prompt path (including unknown slash commands). `Some(None)` is
/// the bare command, answered with the existing local usage; `Some(Some(id))`
/// carries the same argument the TUI sends to `WorkerCommand::UiPreview`.
pub(crate) fn desktop_ui_preview_argument(line: &str) -> Option<Option<&str>> {
    match parse_slash_command(line) {
        SlashCommand::UiPreview(id) => Some(id),
        _ => None,
    }
}

/// The shared, three-way parse of a `/skill` line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SkillInvocation<'a> {
    /// Not a `/skill` line; normal command parsing continues.
    Ordinary,
    /// A complete `/skill <name> <task>` invocation.
    Skill {
        /// Skill name token.
        name: &'a str,
        /// The non-empty task.
        task: &'a str,
    },
    /// `/skill` or `/skill <name>` with no task.
    Incomplete,
}

/// The local usage shown for an incomplete `/skill` command.
pub(crate) const SKILL_USAGE: &str = "usage: /skill <name> <task>\n";

/// Classify a line as ordinary input, a complete skill invocation, or an
/// incomplete `/skill` command.
pub(crate) fn parse_skill_invocation(input: &str) -> SkillInvocation<'_> {
    let Some(rest) = input.strip_prefix("/skill") else {
        return SkillInvocation::Ordinary;
    };
    if rest.is_empty() {
        return SkillInvocation::Incomplete;
    }
    if !rest.chars().next().is_some_and(char::is_whitespace) {
        return SkillInvocation::Ordinary;
    }
    let rest = rest.trim_start();
    if rest.is_empty() {
        return SkillInvocation::Incomplete;
    }
    let Some(split) = rest.find(char::is_whitespace) else {
        return SkillInvocation::Incomplete;
    };
    let name = &rest[..split];
    let task = rest[split..].trim();
    if name.is_empty() || task.is_empty() {
        SkillInvocation::Incomplete
    } else {
        SkillInvocation::Skill { name, task }
    }
}

/// Returns `true` when `line` is an unknown slash command.
///
/// A line is unknown when it starts with `/` after trimming and parses to
/// [`SlashCommand::Prompt`] (the audit's chunk-1 M2 minimal fix). This is
/// the SINGLE unknown-command definition both frontends call (decision 114
/// Q3) — the TUI loop keeps its honesty behavior through this helper and
/// the stdio loop gains the same gate instead of falling through to the
/// prompt path. Compatibility note: a stdio user piping `/-prefixed` prompts
/// loses that ability for non-command strings; the user accepted this
/// ruling (decision 114 Q3).
pub fn is_unknown_slash_command(line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.starts_with('/') {
        return false;
    }
    matches!(parse_slash_command(trimmed), SlashCommand::Prompt(_))
}
