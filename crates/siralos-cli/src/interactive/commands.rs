//! The slash-command vocabulary the interactive frontend owns and
//! dispatches: parsing, the dispatch catalog, and its rendering.

/// One parsed slash-command line: the shared vocabulary both loops
/// dispatch on (T4 consolidation — one match, two writers).
///
/// The stdio loop renders through `writer`; the TUI loop renders through
/// the `TuiSink`. The parse is identical; only the sink differs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SlashCommand<'a> {
    /// `/help` — list the shared command catalog.
    Help,
    /// `/context` — no arguments.
    Context,
    /// `/compact` — manually summarize earlier provider context while idle.
    Compact,
    /// `/init` — draft the root AGENTS.md with the active provider and write
    /// it only after explicit confirmation.
    Init,
    /// `/sessions` — list saved conversations for this workspace.
    Sessions,
    /// `/resume` without an id.
    ResumeUsage,
    /// `/resume <id>` — switch to a saved conversation.
    Resume(&'a str),
    /// `/rewind` without a valid turn count.
    RewindUsage,
    /// `/rewind <turns>` — remove recent conversation turns; files remain.
    Rewind(usize),
    /// `/tools` — no arguments.
    Tools,
    /// `/cost` — no arguments: this session's provider-reported token use.
    Cost,
    /// `/plugins` - no arguments.
    Plugins,
    /// `/rebuild` - reload the workspace declaration, folder skills, and
    /// plugins into the active session.
    Rebuild,
    /// `/new` — clear the current conversation and switch to a new thread
    /// (unscoped TUI/stdio sessions).
    New,
    /// `/clear` — clear the current saved conversation after confirmation.
    Clear,
    /// `/exit` - no arguments.
    Exit,
    /// `/provider` - display-only (U7).
    Provider,
    /// `/provider setup` — guided line-by-line route setup.
    ProviderSetup,
    /// `/provider clear` — remove the configured provider route.
    ProviderClear,
    /// `/model` with optional model id (`None` = bare command).
    /// Bare `/model` shows the applied model (U7); `/model <id>` switches
    /// the live session model and persists it to the trusted user configuration.
    Model(Option<&'a str>),
    /// `/models` — list provider models (I6, blocking GET).
    Models,
    /// `/undo` — restore the most recent restorable change.
    Undo,
    /// `/permissions` — show permission mode and whitelist.
    PermissionsShow,
    /// `/permissions default` — workspace-scoped default permissions.
    PermissionsDefault,
    /// `/permissions full-access` — host-wide full access.
    PermissionsFullAccess,
    /// `/permissions read <path>` — add a positive read whitelist entry.
    PermissionsRead(&'a str),
    /// `/permissions write <path>` — add a positive write whitelist entry.
    PermissionsWrite(&'a str),
    /// `/permissions reset-whitelist` — restore whole-workspace defaults.
    PermissionsResetWhitelist,
    /// `/<skill> <task>` — load one folder skill for this turn.
    Skill {
        /// Folder name of the loaded skill.
        name: &'a str,
        /// The non-empty task that starts the turn.
        task: &'a str,
    },
    /// `/<skill>` without a task.
    SkillUsage(&'a str),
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
        ("/help", "Show available commands"),
        ("/context", "Show context projection"),
        ("/compact", "Compact earlier context into a session-local summary"),
        (
            "/init",
            "Draft AGENTS.md from the repository and write it after confirmation",
        ),
        ("/sessions", "List saved conversations"),
        ("/resume <id>", "Resume a saved conversation"),
        ("/rewind <turns>", "Remove recent conversation turns (files remain)"),
        ("/tools", "List available tools"),
        ("/cost", "Show this session's provider-reported token usage"),
        ("/plugins", "List installed plugins"),
        ("/rebuild", "Reload workspace configuration, skills, and plugins"),
        ("/new", "Start a new conversation"),
        ("/clear", "Clear the current saved conversation"),
        ("/provider", "Show applied provider"),
        ("/provider setup", "Configure a provider route"),
        ("/provider clear", "Clear the provider route"),
        ("/model", "Show applied model"),
        ("/model <id>", "Switch applied model"),
        ("/models", "List available models"),
        ("/undo", "Undo the most recent change"),
        (
            "/permissions",
            "Show or change permissions: default|full-access, read|write <path>, reset-whitelist",
        ),
        ("/exit", "Exit the session"),
    ]
}

/// The full command catalog: built-ins followed by loaded skill commands.
#[must_use]
pub fn slash_command_catalog_for(skills: &[String]) -> Vec<(String, String)> {
    let mut catalog: Vec<(String, String)> = slash_command_catalog()
        .into_iter()
        .map(|(name, description)| (name.to_owned(), description.to_owned()))
        .collect();
    for skill in skills {
        catalog.push((format!("/{skill}"), format!("Run the {skill} skill")));
    }
    catalog
}

/// Render the shared command list for `/help`. Raw text; dispatch sanitizes.
#[must_use]
pub fn slash_command_help() -> String {
    slash_command_help_for(&[])
}

/// Render the command list including one command per loaded skill.
#[must_use]
pub fn slash_command_help_for(skills: &[String]) -> String {
    let mut out = String::from("Commands:\n");
    for (name, description) in slash_command_catalog_for(skills) {
        out.push_str(&format!("  {name} - {description}\n"));
    }
    out
}

/// Whether a folder skill name would collide with a built-in command.
pub(super) fn is_builtin_command_name(name: &str) -> bool {
    matches!(
        name,
        "help"
            | "context"
            | "compact"
            | "init"
            | "sessions"
            | "resume"
            | "rewind"
            | "tools"
            | "cost"
            | "plugins"
            | "models"
            | "model"
            | "provider"
            | "permissions"
            | "undo"
            | "new"
            | "clear"
            | "rebuild"
            | "exit"
            | "skill"
    )
}

/// Parse one trimmed input line into the shared [`SlashCommand`]
/// vocabulary — the SINGLE parser both loops call (T4 consolidation).
///
/// Empty input is the caller's no-op (both loops skip it before parsing);
/// this function maps every other line to exactly one variant.
pub(super) fn parse_slash_command(input: &str) -> SlashCommand<'_> {
    match input {
        "/help" => SlashCommand::Help,
        "/context" => SlashCommand::Context,
        "/compact" => SlashCommand::Compact,
        "/init" => SlashCommand::Init,
        "/sessions" => SlashCommand::Sessions,
        "/resume" => SlashCommand::ResumeUsage,
        "/rewind" => SlashCommand::RewindUsage,
        "/tools" => SlashCommand::Tools,
        "/cost" => SlashCommand::Cost,
        "/plugins" => SlashCommand::Plugins,
        "/rebuild" => SlashCommand::Rebuild,
        "/new" => SlashCommand::New,
        "/clear" => SlashCommand::Clear,
        "/provider" => SlashCommand::Provider,
        "/provider setup" => SlashCommand::ProviderSetup,
        "/provider clear" => SlashCommand::ProviderClear,
        "/undo" => SlashCommand::Undo,
        "/permissions" => SlashCommand::PermissionsShow,
        "/permissions default" => SlashCommand::PermissionsDefault,
        "/permissions full-access" => SlashCommand::PermissionsFullAccess,
        "/permissions reset-whitelist" => {
            SlashCommand::PermissionsResetWhitelist
        }
        "/model" => SlashCommand::Model(None),
        "/models" => SlashCommand::Models,
        "/exit" => SlashCommand::Exit,
        _ => {
            if input.starts_with("/rebuild") {
                // `/rebuild` takes no arguments: anything beyond the exact form
                // stays an unknown command (honesty gate).
                SlashCommand::Prompt(input)
            } else if input.starts_with("/models") {
                SlashCommand::Prompt(input)
            } else if let Some(id) = input.strip_prefix("/resume ") {
                let id = id.trim();
                if id.is_empty() {
                    SlashCommand::ResumeUsage
                } else {
                    SlashCommand::Resume(id)
                }
            } else if let Some(turns) = input.strip_prefix("/rewind ") {
                let turns = turns.trim();
                match turns.parse::<usize>() {
                    Ok(value)
                        if value > 0
                            && value
                                <= siralos_core::tool::MAX_REWIND_TURNS =>
                    {
                        SlashCommand::Rewind(value)
                    }
                    _ => SlashCommand::RewindUsage,
                }
            } else if let Some(id) = input.strip_prefix("/model ") {
                SlashCommand::Model(Some(id))
            } else if let Some(path) = input.strip_prefix("/permissions read ")
            {
                if path.trim().is_empty() {
                    SlashCommand::Prompt(input)
                } else {
                    SlashCommand::PermissionsRead(path.trim())
                }
            } else if let Some(path) =
                input.strip_prefix("/permissions write ")
            {
                if path.trim().is_empty() {
                    SlashCommand::Prompt(input)
                } else {
                    SlashCommand::PermissionsWrite(path.trim())
                }
            } else {
                SlashCommand::Prompt(input)
            }
        }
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
    is_unknown_slash_command_for(line, &[])
}

/// Returns `true` when `line` is an unknown slash command for one catalog.
pub fn is_unknown_slash_command_for(line: &str, skills: &[String]) -> bool {
    let trimmed = line.trim();
    if !trimmed.starts_with('/') {
        return false;
    }
    matches!(parse_input_command(trimmed, skills), SlashCommand::Prompt(_))
}

/// Parse one line against the built-in vocabulary plus loaded skill names.
pub(super) fn parse_input_command<'a>(
    input: &'a str,
    skills: &[String],
) -> SlashCommand<'a> {
    match parse_slash_command(input) {
        SlashCommand::Prompt(_) => parse_skill_command(input, skills)
            .unwrap_or(SlashCommand::Prompt(input)),
        command => command,
    }
}

fn parse_skill_command<'a>(
    input: &'a str,
    skills: &[String],
) -> Option<SlashCommand<'a>> {
    let rest = input.strip_prefix('/')?;
    let (name, tail) = match rest.find(char::is_whitespace) {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    if !skills.iter().any(|skill| skill == name) {
        return None;
    }
    let task = tail.trim();
    if task.is_empty() {
        Some(SlashCommand::SkillUsage(name))
    } else {
        Some(SlashCommand::Skill { name, task })
    }
}
