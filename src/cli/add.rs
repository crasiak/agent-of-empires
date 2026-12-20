//! `agent-of-empires add` command implementation

use crate::daemon::{
    CliCreationOptions, CreateSessionBody, CreationTrustRequest, DaemonClient, DaemonClientError,
    RepoBaseInput, RuntimeHealth, SessionResponse, RUNTIME_PROTOCOL_VERSION,
};
use anyhow::{bail, Context, Result};
use clap::Args;
use std::future::Future;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::pin::Pin;

use crate::session::MAX_INITIAL_PROMPT_BYTES as MAX_PROMPT_BYTES;

fn parse_repo_base(raw: &str) -> Result<(String, String), String> {
    let (repo, branch) = raw
        .split_once('=')
        .ok_or_else(|| format!("expected <repo>=<branch>, got '{raw}'"))?;
    if repo.trim().is_empty() || branch.trim().is_empty() {
        return Err(format!("expected <repo>=<branch>, got '{raw}'"));
    }
    Ok((repo.trim().to_string(), branch.trim().to_string()))
}

fn parse_creation_key(raw: &str) -> Result<String, String> {
    if raw.trim().is_empty() || raw.len() > 200 || raw.chars().any(char::is_control) {
        return Err(
            "creation key must contain 1-200 UTF-8 bytes without control characters".into(),
        );
    }
    Ok(raw.to_owned())
}

#[derive(Args)]
pub struct AddArgs {
    /// Project directory (defaults to current directory). Omit when
    /// using `--scratch`.
    path: Option<PathBuf>,

    /// Session title (defaults to the worktree branch, else the first message of a
    /// Structured session, else a civilization name)
    #[arg(short = 't', long)]
    title: Option<String>,

    /// Prompt for the session name, mirroring the TUI `n` flow. Shows the
    /// generated default; press Enter to accept it. Ignored when --title
    /// is given. Requires an interactive terminal.
    #[arg(short = 'i', long)]
    interactive: bool,

    /// Group path (defaults to parent folder)
    #[arg(short = 'g', long)]
    group: Option<String>,

    /// Command to run (e.g., 'claude' or any other supported agent)
    #[arg(short = 'c', long = "cmd")]
    command: Option<String>,

    /// Named built-in or configured custom agent to run
    #[arg(long = "tool", conflicts_with = "command")]
    tool: Option<String>,

    /// Parent session (creates sub-session, inherits group, not worktree or path).
    /// Without `--worktree` or `--scratch`, opens at `<path>` (default: current
    /// directory) on its checked-out branch. `--scratch` uses a fresh directory.
    #[arg(short = 'P', long)]
    parent: Option<String>,

    /// Fork an existing session: resume its conversation context in a new,
    /// independent session that then diverges. Give the source session's id or
    /// title. Terminal fork; available for agents that support forking
    /// (claude, codex, opencode, pi, prime-agent, omp).
    #[arg(long = "fork-from")]
    fork_from: Option<String>,

    /// Launch the session immediately after creating
    #[arg(short = 'l', long)]
    launch: bool,

    /// Output one JSON object with the resolved session and launch outcome.
    /// Never attaches to the session. Diagnostics remain on stderr.
    #[arg(long, conflicts_with = "interactive")]
    json: bool,

    /// Resolve a prior creation instead of creating another session. Use a globally
    /// unique key per task. A known key ignores new creation arguments and never
    /// relaunches the session; a key owned by another profile is refused. Keys last
    /// until their session is permanently deleted, not forever.
    #[arg(long, value_parser = parse_creation_key)]
    idempotency_key: Option<String>,

    /// Create session in a git worktree for the specified branch
    #[arg(short = 'w', long = "worktree")]
    worktree_branch: Option<String>,

    /// Create a new branch (use with --worktree)
    #[arg(short = 'b', long = "new-branch")]
    create_branch: bool,

    /// Use a generated civilization name as the session title and as the
    /// `{branch}` value of the worktree path template, instead of the branch
    /// name (use with --worktree). The git branch stays as given. Attaching
    /// to an existing worktree keeps its directory and only generates the
    /// title. Cannot be combined with --title, --repo or --project.
    #[arg(
        long = "generated-name",
        requires = "worktree_branch",
        conflicts_with = "title"
    )]
    generated_name: bool,

    /// Branch to base the new worktree branch on (use with --new-branch).
    /// Defaults to the repository's default branch. Useful for stacking
    /// work on top of an in-flight PR branch, hot-fixing a release
    /// branch, or branching off a teammate's branch.
    #[arg(long = "base-branch")]
    base_branch: Option<String>,

    /// Base branch for one repo of a multi-repo workspace, as
    /// `<repo>=<branch>` (repeatable). `<repo>` is the repo's directory name
    /// or the path you passed to `--repo`. Outranks `--base-branch`, which
    /// stays the base for every repo this does not name. Example:
    /// `--base-branch develop --repo-base api=epic/checkout`.
    #[arg(long = "repo-base", value_parser = parse_repo_base)]
    repo_bases: Vec<(String, String)>,

    /// Additional repositories for multi-repo workspace (use with --worktree)
    #[arg(long = "repo", short = 'r')]
    extra_repos: Vec<PathBuf>,

    /// Names of registered projects to include as extra repos (use with --worktree).
    /// Resolves against the union of global + profile project registries.
    #[arg(long = "project")]
    projects: Vec<String>,

    /// Skip `git submodule update --init --recursive` after creating the
    /// worktree, overriding the `worktree.init_submodules` config (default
    /// true). Useful for repos with large or deeply nested submodule trees
    /// that you don't need inside the agent session.
    #[arg(long = "no-submodules")]
    no_submodules: bool,

    /// Create the worktree inside a workspace directory (from
    /// `worktree.workspace_path_template`) even with no `--repo`/`--project`,
    /// so more projects can be attached later without moving the session
    /// (use with --worktree). Overrides `worktree.workspace_by_default`.
    #[arg(
        long = "workspace",
        requires = "worktree_branch",
        conflicts_with_all = ["no_workspace", "generated_name"]
    )]
    workspace: bool,

    /// Create a plain worktree even when `worktree.workspace_by_default` is
    /// on. Ignored when `--repo`/`--project` make a multi-repo workspace.
    #[arg(long = "no-workspace")]
    no_workspace: bool,

    /// Run session in a container sandbox
    #[arg(short = 's', long)]
    sandbox: bool,

    /// Custom container image for sandbox (implies --sandbox)
    #[arg(long = "sandbox-image")]
    sandbox_image: Option<String>,

    /// Create a host session even when `sandbox.enabled_by_default` is on. Also wins over the
    /// project's own sandbox setting. Cannot be combined with --fork-from.
    #[arg(long = "no-sandbox", conflicts_with_all = ["sandbox", "sandbox_image"])]
    no_sandbox: bool,

    /// Env var for the host `before_start` hook only, never the container
    /// (`KEY=VALUE` or `KEY`; repeatable; requires --sandbox)
    #[arg(long = "hook-env", value_name = "KEY[=VALUE]")]
    hook_env: Vec<String>,

    /// Enable YOLO mode (skip permission prompts)
    #[arg(short = 'y', long)]
    yolo: bool,

    /// Automatically trust this repository's hooks and project-local MCP
    /// servers without prompting
    #[arg(long = "trust-hooks")]
    trust_hooks: bool,

    /// Create the session without running its on_create hooks, so a failing
    /// setup script does not roll the session back. on_launch hooks still run
    #[arg(long = "skip-on-create")]
    skip_on_create: bool,

    /// Extra arguments to append after the agent binary
    #[arg(long, allow_hyphen_values = true)]
    extra_args: Option<String>,

    /// Override the agent binary command
    #[arg(long)]
    cmd_override: Option<String>,

    /// Render this session in the structured view (ACP-based native
    /// rendering) instead of the Agent's default view. Without this (or
    /// `--agent`) the session opens in the view configured for its Agent:
    /// `acp.structured_view_agents` first, then `acp.structured_view`, and
    /// terminal view for an Agent that cannot run structured view. Ignored
    /// for tools with no ACP adapter.
    #[arg(long = "structured-view")]
    structured_view: bool,

    /// Render this session in the terminal view even when its Agent's
    /// configured default view is structured.
    #[arg(long = "terminal-view", conflicts_with_all = ["structured_view", "agent"])]
    terminal_view: bool,

    /// First turn sent to the agent once it is ready. A structured session gets
    /// it when `aoe serve` starts the worker. A terminal session keeps it until
    /// the agent starts (`--launch`, or later from the dashboard or TUI) and
    /// types it into a known agent: one with a ready marker, or one without,
    /// which gets 5 seconds to start. A shell and a `--cmd-override` command are
    /// refused here, with nothing created. A terminal session whose agent times
    /// out or shows a dialog carries `initial_prompt_error`.
    #[arg(long, conflicts_with = "prompt_file")]
    prompt: Option<String>,

    /// Read the first turn from a file. Same rules as `--prompt`.
    #[arg(long = "prompt-file", value_name = "PATH", conflicts_with = "prompt")]
    prompt_file: Option<PathBuf>,

    /// Pick a specific ACP agent for the structured view (e.g., claude-code,
    /// codex).
    #[arg(long = "agent")]
    agent: Option<String>,

    /// Override the model used by the ACP agent (e.g., claude-opus-4-7,
    /// gpt-5, gemini-2.5-pro). Forwarded to the agent at session start.
    #[arg(long = "model")]
    model: Option<String>,

    /// Reasoning effort for the ACP agent (e.g., low, medium, high). Checked
    /// against the agent's known thought-level choices when cached. Structured
    /// view only.
    #[arg(long = "effort")]
    effort: Option<String>,

    /// Create the session in a fresh scratch directory under
    /// `<app_dir>/scratch/<id>/` instead of a project path. The directory is
    /// removed when the session is deleted (unless `aoe rm` is given
    /// `--keep-scratch`). Mutually exclusive with worktree-related flags.
    #[arg(
        long = "scratch",
        conflicts_with_all = [
            "worktree_branch",
            "create_branch",
            "base_branch",
            "repo_bases",
            "extra_repos",
            "projects",
            "no_submodules",
            "workspace",
        ]
    )]
    scratch: bool,
}

/// The `--prompt` / `--prompt-file` text, validated before anything is created.
/// Kept as typed: only blankness is judged on the trimmed text.
fn resolve_initial_prompt(args: &AddArgs) -> Result<Option<String>> {
    let text = match (&args.prompt, &args.prompt_file) {
        (Some(text), _) => text.clone(),
        (None, Some(path)) => {
            let meta = std::fs::metadata(path)
                .with_context(|| format!("Failed to read prompt file: {}", path.display()))?;
            if !meta.is_file() {
                bail!("Prompt file is not a regular file: {}", path.display());
            }
            if meta.len() > MAX_PROMPT_BYTES as u64 {
                bail!(prompt_too_large());
            }
            std::fs::read_to_string(path)
                .with_context(|| format!("Failed to read prompt file: {}", path.display()))?
        }
        (None, None) => return Ok(None),
    };
    if text.len() > MAX_PROMPT_BYTES {
        bail!(prompt_too_large());
    }
    if text.trim().is_empty() {
        bail!("The initial prompt cannot be empty");
    }
    Ok(Some(text))
}

/// The refusal for a terminal first turn the daemon could never type: it needs a
/// known agent's input box, so a shell and a command override are turned away
/// here instead of failing at launch.
const PROMPT_UNDELIVERABLE: &str =
    "--prompt needs an agent whose input box AoE can see, so this terminal session would never \
     type it: a shell and a command override (flag or config) are refused here rather than after \
     launch.\n\
     Pass --structured-view (or --agent) to send the prompt as the session's first turn.";

/// Whether a terminal session for these arguments runs a known agent's own
/// program. Mirrors `wait_for_terminal_agent`, which refuses a shell and a
/// wrapper; an agent without a ready marker is typed into after a default wait.
///
/// The plugin registry and config are the local ones: a daemon that serves
/// another profile, or the only install of a plugin, can still refuse the
/// delivery it owns.
fn terminal_prompt_is_deliverable(profile: &str, args: &AddArgs) -> bool {
    let Some(tool) = args
        .tool
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    else {
        // No --tool: the row runs a shell.
        return false;
    };
    let config = crate::session::config::repo_config::resolve_config_with_repo(
        profile,
        args.path.as_deref().unwrap_or(std::path::Path::new(".")),
    )
    .ok();
    let custom_names: Vec<&str> = config
        .iter()
        .flat_map(|config| config.session.custom_agents.iter())
        .filter(|(_, command)| !command.trim().is_empty())
        .map(|(name, _)| name.as_str())
        .collect();
    // An override replaces that program, so the markers describe a different
    // one; the drain refuses it for the same reason.
    let launched = args
        .cmd_override
        .clone()
        .filter(|command| !command.trim().is_empty())
        .or_else(|| {
            config.as_ref().and_then(|config| {
                let resolved = config.session.resolve_tool_command(tool);
                (!resolved.is_empty()).then_some(resolved)
            })
        });
    // A retained native session keeps its binary as a valid override while a
    // plugin takes the agent over, with the markers of that binary.
    let native = crate::agents::get_agent(tool).or_else(|| crate::agents::native_definition(tool));
    if let (Some(launched), Some(native)) = (&launched, native) {
        if launched == native.binary {
            return true;
        }
    }
    // The program the agent is built to run. A plugin agent stands in for the
    // built-in table, so its declaration is the only place its command can come from.
    let own: String = match crate::agents::get_agent(tool) {
        Some(agent) => agent.binary.to_string(),
        None => match crate::plugin::agent_integration::declared_launch(tool, custom_names) {
            Some((own, _markers)) => own,
            None => return false,
        },
    };
    launched.is_none_or(|launched| launched == own)
}

fn prompt_too_large() -> String {
    format!(
        "The initial prompt is larger than {} KiB",
        MAX_PROMPT_BYTES / 1024
    )
}

struct CreationInputs {
    initial_prompt: Option<String>,
    sandbox: bool,
    branch: Option<String>,
}

fn creation_inputs(profile: &str, args: &AddArgs) -> Result<CreationInputs> {
    if args.interactive && !std::io::stdin().is_terminal() {
        bail!("--interactive requires a terminal; pass --title for non-interactive naming");
    }
    let initial_prompt = resolve_initial_prompt(args)?;
    if args
        .tool
        .as_deref()
        .is_some_and(|tool| tool.trim().is_empty())
    {
        bail!("--tool requires a non-empty agent name");
    }
    if initial_prompt.is_some()
        && !(args.structured_view || args.agent.is_some())
        && !terminal_prompt_is_deliverable(profile, args)
    {
        bail!(PROMPT_UNDELIVERABLE);
    }
    if args.scratch && args.path.is_some() {
        bail!("Cannot specify a project path with --scratch");
    }
    let sandbox = args.sandbox || args.sandbox_image.is_some();
    if !args.hook_env.is_empty() && !sandbox {
        bail!("--hook-env requires --sandbox");
    }
    let branch = args
        .worktree_branch
        .as_deref()
        .map(str::trim)
        .filter(|b| !b.is_empty());
    if (!args.extra_repos.is_empty()
        || !args.projects.is_empty()
        || !args.repo_bases.is_empty()
        || args.generated_name)
        && branch.is_none()
    {
        bail!("--repo/--project/--repo-base/--generated-name requires --worktree with a non-empty branch name");
    }
    if args.generated_name && (!args.extra_repos.is_empty() || !args.projects.is_empty()) {
        bail!("--generated-name does not apply to multi-repo workspaces");
    }
    if args.workspace && branch.is_none() {
        bail!("--workspace requires --worktree with a non-empty branch name");
    }
    Ok(CreationInputs {
        initial_prompt,
        sandbox,
        branch: branch.map(str::to_owned),
    })
}

enum CreationDecision<'a> {
    Existing(&'a SessionResponse),
    New(CreationInputs),
}

fn resolve_creation<'a>(
    args: &AddArgs,
    rows: &'a [SessionResponse],
    key: &str,
    profile: &str,
    inputs: Option<CreationInputs>,
) -> Result<CreationDecision<'a>> {
    if let Some(row) = existing_creation(rows, key, profile)? {
        return Ok(CreationDecision::Existing(row));
    }
    Ok(CreationDecision::New(match inputs {
        Some(inputs) => inputs,
        None => creation_inputs(profile, args)?,
    }))
}

#[tracing::instrument(target = "cli.add", skip_all, fields(profile = %profile))]
pub async fn run(profile: &str, args: AddArgs) -> Result<()> {
    use crate::acp::client::{require_daemon, HttpClient};
    let inputs = args
        .idempotency_key
        .is_none()
        .then(|| creation_inputs(profile, &args))
        .transpose()?;
    let endpoint = require_daemon().await?;
    let local = endpoint.unix_path().is_some();
    let http = HttpClient::new(endpoint)?;
    let profile = super::send::resolve_profile(&http, profile).await?;
    let client = http.daemon_client().await?;
    let info = client.runtime_info().await?;
    anyhow::ensure!(
        info.protocol_version == RUNTIME_PROTOCOL_VERSION && info.health == RuntimeHealth::Healthy,
        "Daemon runtime unavailable or incompatible; run `aoe serve --restart`"
    );
    let epoch = info.epoch.clone();
    let rows = client
        .list_sessions(Some(crate::session::SessionScope::All))
        .await?
        .sessions;
    let key = args
        .idempotency_key
        .clone()
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let CreationInputs {
        initial_prompt,
        sandbox,
        branch,
    } = match resolve_creation(&args, &rows, &key, &profile, inputs)? {
        CreationDecision::Existing(row) => {
            if args.json {
                print_creation_json(row, CreationDisposition::Existing, None, None)?;
            } else {
                println!("Resolved existing session: {} ({})", row.title, row.id);
            }
            if args.launch {
                eprintln!("Existing creation was not relaunched; inspect the session before starting it explicitly");
            }
            return Ok(());
        }
        CreationDecision::New(inputs) => inputs,
    };
    let branch = branch.as_deref();
    anyhow::ensure!(
        !info.read_only && !info.cityhall_mode,
        "Daemon does not permit CLI creation"
    );
    anyhow::ensure!(
        info.cli_creation,
        "Daemon does not support CLI creation; run `aoe serve --restart`"
    );
    anyhow::ensure!(
        !args.no_sandbox || info.cli_no_sandbox,
        "Daemon does not support --no-sandbox; upgrade the Daemon"
    );
    let mut path = if args.scratch || args.fork_from.is_some() {
        String::new()
    } else {
        host_path(args.path.as_deref(), local)?
    };
    let mut inherited_tool = None;
    let mut offer_sandbox = if args.sandbox || args.sandbox_image.is_some() {
        Some(true)
    } else if args.no_sandbox {
        Some(false)
    } else {
        None
    };
    if let Some(source) = args.fork_from.as_deref() {
        let row = select_source(&rows, &profile, source)?;
        path = row.project_path.clone();
        inherited_tool = Some(row.tool.clone());
        if offer_sandbox.is_none() {
            offer_sandbox = Some(row.is_sandboxed);
        }
    }
    let mut title = args.title.as_deref().map(str::trim).map(str::to_owned);
    let review = client
        .review_creation_trust(
            &CreationTrustRequest {
                path: path.clone(),
                profile: Some(profile.clone()),
                scratch: args.scratch,
                generated_worktree_branch: (args.generated_name && args.interactive)
                    .then(|| branch.unwrap_or_default().to_owned()),
                create_new_branch: args.create_branch,
            },
            &epoch,
        )
        .await
        .map_err(|error| with_missing_path(error.into(), &path))?;
    if args.interactive && title.is_none() {
        let titles: Vec<&str> = rows.iter().map(|row| row.title.as_str()).collect();
        let default = if args.generated_name {
            review
                .suggested_title
                .clone()
                .context("Daemon omitted generated worktree title")?
        } else {
            branch
                .map(str::to_owned)
                .unwrap_or_else(|| crate::session::civilizations::generate_random_title(&titles))
        };
        title = Some(prompt_title(&default)?);
    }
    let trust = if !review.hooks_need_trust && !review.mcp_need_trust || args.trust_hooks {
        true
    } else if std::io::stdin().is_terminal() {
        for group in crate::session::config::repo_config::hook_display_groups(
            &review.merged_hooks,
            &review.repo_hooks,
            true,
        ) {
            eprintln!("{}:{}", group.name, group.source_label());
            for command in group.commands {
                eprintln!("  {command}");
            }
        }
        for server in &review.mcp_summaries {
            eprintln!("  {server}");
        }
        prompt_trust()?
    } else {
        false
    };
    if args.interactive {
        let tool = args
            .tool
            .clone()
            .or_else(|| args.command.clone())
            .unwrap_or_default();
        prompt_companion_extension(
            &client,
            &profile,
            &path,
            &tool,
            offer_sandbox,
            inherited_tool.as_deref(),
        )
        .await?;
    }

    let body = CreateSessionBody {
        tailored: None,
        title,
        title_typed: args.title.is_some() || args.interactive,
        size: crate::terminal::get_size().and_then(|(cols, rows)| {
            Some(crate::daemon::TerminalSize {
                cols: std::num::NonZeroU16::new(cols)?,
                rows: std::num::NonZeroU16::new(rows)?,
            })
        }),
        path,
        tool: args.tool.unwrap_or_default(),
        group: args.group.as_deref().unwrap_or_default().trim().to_owned(),
        yolo_mode: args.yolo,
        worktree_enabled: branch.is_some(),
        worktree_branch: branch.map(str::to_owned),
        workspace: false,
        create_new_branch: args.create_branch,
        base_branch: args.base_branch,
        sandbox,
        sandbox_image: args.sandbox_image,
        pull_latest_image: false,
        extra_args: args.extra_args.unwrap_or_default(),
        extra_env: Vec::new(),
        hook_env: explicit_hook_env(&args.hook_env),
        initial_prompt,
        issue_text: None,
        extra_repo_paths: args
            .extra_repos
            .iter()
            .map(|path| host_path(Some(path), local))
            .collect::<Result<_>>()?,
        repo_bases: args
            .repo_bases
            .into_iter()
            .map(|(repo, base_branch)| {
                let raw = std::path::Path::new(&repo);
                let repo = if args.extra_repos.iter().any(|path| path == raw)
                    || args.path.as_deref() == Some(raw)
                {
                    host_path(Some(raw), local)?
                } else {
                    repo
                };
                Ok(RepoBaseInput { repo, base_branch })
            })
            .collect::<Result<_>>()?,
        command_override: args.cmd_override.unwrap_or_default(),
        custom_instruction: None,
        suggestion: None,
        profile: Some(profile.clone()),
        // Omitted unless a flag asks for a view, so the Daemon opens the Agent's
        // configured default view. A terminal fork keeps its required terminal view.
        view: if args.structured_view || args.agent.is_some() {
            Some(crate::session::View::Structured)
        } else if args.terminal_view || args.fork_from.is_some() {
            Some(crate::session::View::Terminal)
        } else {
            None
        },
        agent_name: args.agent,
        agent_model: args.model,
        agent_effort: args.effort,
        scratch: args.scratch,
        trust_hooks: Some(trust),
        trust_review: Some(review.fingerprint),
        skip_on_create: args.skip_on_create,
        import_acp_session_id: None,
        fork_from: None,
        fork_session_id: None,
        callback_url: None,
        idempotency_key: Some(key.clone()),
        retry_origin: None,
        // The CLI names its parent by selector in `cli.parent`, resolved on the Daemon host.
        parent_session_id: None,
        mcp_access: None,
        cli: Some(CliCreationOptions {
            parent: args.parent,
            projects: args.projects,
            command: args.command,
            fork_source: args.fork_from,
            generated_name: args.generated_name,
            no_submodules: args.no_submodules,
            workspace: match (args.workspace, args.no_workspace) {
                (true, _) => Some(true),
                (_, true) => Some(false),
                _ => None,
            },
            no_sandbox: args.no_sandbox,
            worktree_path_id: review.worktree_path_id,
        }),
    };
    let signal = tokio::signal::ctrl_c();
    tokio::pin!(signal);
    let observed = create_and_observe(&client, &body, &epoch, &key, signal.as_mut())
        .await
        .map_err(with_skip_hint)
        .map_err(|error| {
            let existing = body.worktree_branch.as_deref();
            with_create_branch_hint(error, existing.filter(|_| !body.create_new_branch))
        })?;
    let row = observed.session;
    anyhow::ensure!(
        row.profile == profile,
        "Creation key belongs to profile '{}', not '{}'; no session was launched",
        row.profile,
        profile
    );
    for warning in &row.warnings {
        eprintln!("Warning: {warning}");
    }
    if !args.json {
        println!("✓ Added session: {}", row.title);
        println!("  Profile: {}", row.profile);
        println!("  Path:    {}", row.project_path);
        println!("  Group:   {}", row.group_path);
        println!("  ID:      {}", row.id);
        if let Some(command) = body
            .cli
            .as_ref()
            .and_then(|options| options.command.as_deref())
        {
            println!("  Cmd:     {command}");
        }
        if let Some(parent) = &row.parent_session_id {
            println!("  Parent:  {parent}");
        }
        if row.is_sandboxed {
            println!("  Sandbox: enabled");
        }
        if row.scratch {
            println!("  Scratch:  yes");
        }
        if row.yolo_mode {
            println!("  YOLO:    enabled");
        }
        if row.created_without_setup {
            println!("  Setup:   skipped (on_create hooks did not run)");
        }
        if !row.workspace_repos.is_empty() {
            println!("  Workspace: {} repos", row.workspace_repos.len());
            for repo in &row.workspace_repos {
                println!("    - {} ({})", repo.name, repo.worktree_path);
            }
        }
    }
    let launch_requested = args.launch
        && row.view == crate::session::View::Terminal
        && observed.disposition == CreationDisposition::Created;
    if args.launch && !launch_requested && row.view == crate::session::View::Terminal {
        eprintln!("Replayed or reconciled creation was not launched; inspect the session before starting it explicitly");
    }
    let launch_result = if launch_requested {
        let request = crate::daemon::StartSessionBody {
            size: crate::terminal::get_size().and_then(|(cols, rows)| {
                Some(crate::daemon::TerminalSize {
                    cols: std::num::NonZeroU16::new(cols)?,
                    rows: std::num::NonZeroU16::new(rows)?,
                })
            }),
        };
        await_launch(
            async { Ok(client.ensure_agent(&row.id, &request, &epoch).await?) },
            signal.as_mut(),
        )
        .await
        .with_context(|| {
            format!(
                "Session {} was resolved, but launch was not confirmed; inspect it before retrying",
                row.id
            )
        })
        .map(Some)
    } else {
        Ok(None)
    };
    if args.json {
        print_creation_json(
            &row,
            observed.disposition,
            launch_result
                .as_ref()
                .ok()
                .and_then(|receipt| receipt.as_ref())
                .map(|receipt| &receipt.outcome),
            launch_result
                .as_ref()
                .err()
                .map(|error| format!("{error:#}")),
        )?;
        launch_result?;
        return Ok(());
    }
    let launch = launch_result?;
    if launch_requested {
        if local && std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
            let mut connection =
                crate::daemon::RuntimeConnection::connect(&require_daemon().await?, Some(&profile))
                    .await?;
            anyhow::ensure!(
                connection.native_interaction_allowed() && connection.info().epoch == epoch,
                "Daemon changed before attachment; session was created, attach explicitly"
            );
            let receipt = launch.context("Daemon launch receipt unavailable")?;
            tokio::time::timeout(std::time::Duration::from_secs(15), async {
                while connection.snapshot().cursor.revision < receipt.cursor.revision {
                    connection.next_snapshot().await?;
                }
                Ok::<_, crate::daemon::RuntimeConnectionError>(())
            })
            .await??;
            anyhow::ensure!(
                connection.native_interaction_allowed()
                    && connection.snapshot().cursor.epoch == receipt.cursor.epoch
                    && connection
                        .snapshot()
                        .contents
                        .sessions
                        .iter()
                        .any(|current| current.id == row.id
                            && current.lifecycle_generation
                                == receipt.outcome.lifecycle_generation
                            && current.agent_pane.tmux_session.as_deref()
                                == Some(receipt.outcome.tmux_session.as_str())),
                "Session changed before attachment; attach explicitly"
            );
            crate::tmux::Session::from_name(&receipt.outcome.tmux_session).attach()?;
        } else {
            println!("(session started without local attachment; use the Daemon host or dashboard to view it)");
        }
    } else if row.view == crate::session::View::Structured {
        println!("Structured session lifecycle is managed by the Daemon.");
    } else if local {
        println!(
            "Start with: aoe -p {} session start {}",
            shell_words::quote(&profile),
            shell_words::quote(&row.id)
        );
    } else {
        println!(
            "On the Daemon host, start with: aoe -p {} session start {}",
            shell_words::quote(&profile),
            shell_words::quote(&row.id)
        );
        println!("Or use the Daemon dashboard to start the session.");
    }
    Ok(())
}

fn existing_creation<'a>(
    rows: &'a [SessionResponse],
    key: &str,
    profile: &str,
) -> Result<Option<&'a SessionResponse>> {
    let row = rows
        .iter()
        .find(|row| row.idempotency_key.as_deref() == Some(key));
    if let Some(row) = row {
        anyhow::ensure!(
            row.profile == profile,
            "Creation key belongs to profile '{}', not '{}'; no session was launched",
            row.profile,
            profile
        );
        anyhow::ensure!(
            !row.status.eq_ignore_ascii_case("creating"),
            "Creation outcome unknown for request {key}; session {} is still creating",
            row.id
        );
    }
    Ok(row)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum CreationDisposition {
    Created,
    Existing,
    Reconciled,
}

#[derive(Debug)]
struct ObservedCreation {
    session: SessionResponse,
    disposition: CreationDisposition,
}

#[derive(serde::Serialize)]
struct CreationJson<'a> {
    creation: CreationDisposition,
    session: &'a SessionResponse,
    launch: Option<&'a crate::daemon::TerminalTarget>,
    launch_error: Option<String>,
}

fn print_creation_json(
    session: &SessionResponse,
    creation: CreationDisposition,
    launch: Option<&crate::daemon::TerminalTarget>,
    launch_error: Option<String>,
) -> Result<()> {
    super::output::print_json(&CreationJson {
        creation,
        session,
        launch,
        launch_error,
    })
}

fn host_path(path: Option<&std::path::Path>, local: bool) -> Result<String> {
    if !local {
        let path = path
            .and_then(std::path::Path::to_str)
            .context("A remote Daemon requires an explicit absolute host path (or --scratch)")?;
        anyhow::ensure!(
            path.starts_with('/'),
            "Remote project and repository paths must be absolute paths on the Daemon host"
        );
        return Ok(path.to_owned());
    }
    let path = match path {
        Some(path) => path.to_path_buf(),
        None => std::env::current_dir()?,
    };
    let path = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()?.join(path)
    };
    path.into_os_string()
        .into_string()
        .map_err(|_| anyhow::anyhow!("Project path must be UTF-8"))
}

fn select_source<'a>(
    rows: &'a [SessionResponse],
    profile: &str,
    selector: &str,
) -> Result<&'a SessionResponse> {
    let rows: Vec<_> = rows.iter().filter(|row| row.profile == profile).collect();
    Ok(*super::resolve_session(selector, &rows)?)
}

fn prompt_title(default: &str) -> Result<String> {
    use std::io::Write;
    eprint!("Session name [{default}]: ");
    std::io::stderr().flush()?;
    let mut input = String::new();
    std::io::stdin().read_line(&mut input)?;
    Ok(if input.trim().is_empty() {
        default.to_owned()
    } else {
        input.trim().to_owned()
    })
}

fn prompt_trust() -> Result<bool> {
    use std::io::Write;
    eprint!("Trust this repo (hooks and project MCP shown above)? [y/N] ");
    std::io::stderr().flush()?;
    let mut input = String::new();
    std::io::stdin().read_line(&mut input)?;
    Ok(input.trim().eq_ignore_ascii_case("y"))
}

/// Offer the agent's companion extension once and send the answer to the Daemon.
async fn prompt_companion_extension(
    client: &crate::daemon::DaemonClient,
    profile: &str,
    path: &str,
    tool: &str,
    sandbox: Option<bool>,
    inherited_tool: Option<&str>,
) -> Result<()> {
    use std::io::Write;
    let query = crate::daemon::AgentExtensionOfferQuery {
        tool: tool.to_string(),
        profile: profile.to_string(),
        path: path.to_string(),
        sandbox,
        inherited_tool: inherited_tool.map(str::to_owned),
    };
    let offer = match client.agent_extension_offer(&query).await {
        Ok(Some(offer)) => offer,
        Ok(None) => return Ok(()),
        Err(error) => {
            eprintln!("warning: could not check the companion extension offer: {error}");
            return Ok(());
        }
    };
    eprintln!(
        "The plugin for {} ships {} companion extension. Files AoE writes:",
        offer.display_name,
        if offer.is_update {
            "a new version of its"
        } else {
            "a"
        }
    );
    for target in &offer.targets {
        eprintln!("  {target}");
    }
    eprintln!(
        "The extension runs inside the agent, so it can read what the agent sees, including prompts."
    );
    eprintln!(
        "{}",
        if offer.is_update {
            "No keeps the installed files; AoE asks again when a later version changes them."
        } else {
            "No is remembered: AoE does not ask again for this agent."
        }
    );
    eprint!(
        "{} it for this machine? [y/N] ",
        if offer.is_update { "Update" } else { "Install" }
    );
    std::io::stderr().flush()?;
    let mut input = String::new();
    std::io::stdin().read_line(&mut input)?;
    let decision = crate::daemon::AgentExtensionDecision {
        plugin_id: offer.plugin_id,
        plugin_version: offer.plugin_version,
        tool: offer.tool,
        profile: profile.to_string(),
        path: path.to_string(),
        targets: offer.targets,
        action: if input.trim().eq_ignore_ascii_case("y") {
            crate::daemon::AgentExtensionAction::Install
        } else {
            crate::daemon::AgentExtensionAction::Skip
        },
    };
    if let Err(error) = client.decide_agent_extension(&decision).await {
        eprintln!("warning: the companion extension was not installed: {error}");
    }
    Ok(())
}

fn explicit_hook_env(entries: &[String]) -> Vec<String> {
    for warning in crate::session::validate_env_entries(entries) {
        eprintln!(
            "warning: {}",
            warning.replace("empty in the container", "skipped by the host hook")
        );
    }
    entries
        .iter()
        .filter_map(|entry| {
            let (key, value) = match entry.split_once('=') {
                Some((key, value)) => (key, crate::session::environment::resolve_env_value(value)),
                None => (entry.as_str(), std::env::var(entry).ok()),
            };
            value.map(|value| {
                let escape = if value.starts_with('$') { "$" } else { "" };
                format!("{key}={escape}{value}")
            })
        })
        .collect()
}

async fn await_launch<T>(
    launch: impl Future<Output = Result<T>>,
    signal: Pin<&mut impl Future<Output = std::io::Result<()>>>,
) -> Result<T> {
    // A queued interrupt must prevent submitting the next lifecycle mutation.
    tokio::select! {
        biased;
        result = signal => {
            result.context("Failed to listen for launch interruption")?;
            bail!("Launch interrupted");
        }
        result = launch => result,
    }
}

async fn create_and_observe(
    client: &DaemonClient,
    body: &CreateSessionBody,
    epoch: &str,
    key: &str,
    mut signal: Pin<&mut impl Future<Output = std::io::Result<()>>>,
) -> Result<ObservedCreation> {
    let create =
        client.create_session_with_disposition(body, epoch, crate::daemon::PromptOrigin::Cli);
    tokio::pin!(create);
    let (state, changes) = tokio::sync::watch::channel((false, false));
    let observation = observe_creation(client, body, epoch, key, changes);
    tokio::pin!(observation);
    let deadline = tokio::time::sleep(std::time::Duration::from_secs(30 * 60));
    tokio::pin!(deadline);
    let mut pending = true;
    let mut cancel = false;
    loop {
        tokio::select! {
            result = &mut create, if pending => {
                pending = false;
                match result {
                    Ok((receipt, created)) if !cancel => return Ok(ObservedCreation {
                        session: receipt.outcome,
                        disposition: if created { CreationDisposition::Created } else { CreationDisposition::Existing },
                    }),
                    Ok(_) => bail!("Creation finished before cancellation; inspect request {key} before taking further action"),
                    Err(error) if definitive(&error) => return Err(error.into()),
                    Err(error) => eprintln!("Creation reply unavailable ({error}); reconciling request {key}, never resubmitting"),
                }
                state.send_replace((cancel, true));
                deadline.as_mut().reset(tokio::time::Instant::now() + std::time::Duration::from_secs(30));
            }
            result = &mut observation => return result.map(|session| ObservedCreation {
                session,
                disposition: CreationDisposition::Reconciled,
            }),
            result = &mut signal, if !cancel => {
                result.context("Failed to listen for cancellation")?;
                cancel = true;
                state.send_replace((true, !pending));
                eprintln!("Cancelling creation {key}; waiting for the Daemon");
            }
            _ = &mut deadline => bail!("Creation outcome unknown for request {key}; check the Daemon session list before creating again"),
        }
    }
}

async fn observe_creation(
    client: &DaemonClient,
    body: &CreateSessionBody,
    epoch: &str,
    key: &str,
    changes: tokio::sync::watch::Receiver<(bool, bool)>,
) -> Result<SessionResponse> {
    let mut poll = tokio::time::interval(std::time::Duration::from_millis(200));
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut cancel_sent = false;
    let mut previous = String::new();
    let mut previous_output = Vec::<String>::new();
    loop {
        poll.tick().await;
        if let Ok(progress) = client.creation_progress(key).await {
            let message = progress.hook.as_deref().unwrap_or(&progress.stage);
            if message != previous {
                eprintln!("{message}");
                previous = message.to_owned();
            }
            let overlap = (0..=previous_output.len().min(progress.output.len()))
                .rev()
                .find(|&length| {
                    previous_output[previous_output.len() - length..] == progress.output[..length]
                })
                .unwrap_or(0);
            for line in &progress.output[overlap..] {
                eprintln!("{line}");
            }
            previous_output = progress.output;
        }
        let (cancel, reconcile) = *changes.borrow();
        if !cancel && !reconcile {
            continue;
        }
        let snapshot = client.runtime_snapshot(epoch).await
            .with_context(|| format!("Creation outcome unknown for request {key}; do not create again without checking the Daemon"))?;
        anyhow::ensure!(
            snapshot.contents.health == RuntimeHealth::Healthy,
            "Creation outcome unknown for request {key}; Daemon state is not healthy"
        );
        if let Some(row) = snapshot.contents.sessions.into_iter().find(|row| {
            row.idempotency_key.as_deref() == Some(key)
                && Some(row.profile.as_str()) == body.profile.as_deref()
        }) {
            if row.status.eq_ignore_ascii_case("creating") {
                if cancel && !cancel_sent {
                    client.cancel_creation(&row.id, epoch).await
                        .context("Creation cancellation was not confirmed; inspect the Daemon before taking further action")?;
                    cancel_sent = true;
                }
            } else if creation_is_final(&row) {
                if cancel {
                    bail!(
                        "Creation settled before cancellation; inspect session {}",
                        row.id
                    );
                }
                return Ok(row);
            }
        }
    }
}

fn creation_is_final(row: &SessionResponse) -> bool {
    row.lifecycle_reservation.is_none()
        && match row.view {
            crate::session::View::Terminal => row.status.eq_ignore_ascii_case("stopped"),
            crate::session::View::Structured => ["running", "waiting", "idle", "stopped"]
                .iter()
                .any(|status| row.status.eq_ignore_ascii_case(status)),
        }
}

/// Names the way past a failed on_create hook, which rolled the creation back.
fn with_skip_hint(error: anyhow::Error) -> anyhow::Error {
    match error.downcast_ref::<DaemonClientError>() {
        Some(DaemonClientError::Status {
            code: Some(crate::daemon::ApiErrorCode::CreateHookFailed),
            ..
        }) => anyhow::anyhow!(
            "{error:#}\nRerun with --skip-on-create to keep the session without running on_create."
        ),
        _ => error,
    }
}

fn error_code(error: &anyhow::Error) -> Option<crate::daemon::ApiErrorCode> {
    match error.downcast_ref::<DaemonClientError>() {
        Some(DaemonClientError::Status { code, .. }) => *code,
        _ => None,
    }
}

/// Names the path the CLI sent, which a refusal without a readable body cannot.
fn with_missing_path(error: anyhow::Error, path: &str) -> anyhow::Error {
    match error_code(&error) {
        Some(crate::daemon::ApiErrorCode::WorkingDirMissing) => {
            anyhow::anyhow!("Path does not exist where the Daemon runs: {path}")
        }
        _ => error,
    }
}

/// `-w <branch>` without `-b` checks out an existing branch; name the flag that creates one.
fn with_create_branch_hint(error: anyhow::Error, existing_branch: Option<&str>) -> anyhow::Error {
    match (existing_branch, error_code(&error)) {
        (Some(branch), Some(crate::daemon::ApiErrorCode::BranchNotFound)) => {
            anyhow::anyhow!("{error:#}\nPass -b to create branch '{branch}'.")
        }
        _ => error,
    }
}

fn definitive(error: &DaemonClientError) -> bool {
    matches!(error, DaemonClientError::Status { status, code, .. }
        if status.is_client_error() && *status != reqwest::StatusCode::REQUEST_TIMEOUT
            && *code != Some(crate::daemon::ApiErrorCode::CreateOutcomeUnknown))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn concurrent_replay_retains_authoritative_creation_disposition() {
        use axum::{http::StatusCode, routing::post, Json, Router};
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let creates = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let app = Router::new().route("/api/sessions", post({
            let creates = creates.clone();
            move |headers: axum::http::HeaderMap| {
                let creates = creates.clone();
                let barrier = barrier.clone();
                async move {
                    assert_eq!(headers[crate::daemon::PromptOrigin::HEADER], "cli");
                    let fresh = creates.fetch_add(1, Ordering::SeqCst) == 0;
                    barrier.wait().await;
                    (
                        if fresh { StatusCode::CREATED } else { StatusCode::OK },
                        [(crate::daemon::RUNTIME_EPOCH_HEADER, "epoch"), (crate::daemon::RUNTIME_REVISION_HEADER, "1")],
                        Json(serde_json::json!({"id": "same-session", "profile": "owner", "status": "stopped"})),
                    )
                }
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client =
            DaemonClient::new(&format!("http://{}", listener.local_addr().unwrap()), None).unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let body: CreateSessionBody = serde_json::from_value(serde_json::json!({
            "path": "/repo", "tool": "pi", "profile": "owner", "idempotency_key": "same-key", "cli": {},
        })).unwrap();
        let first = std::future::pending::<std::io::Result<()>>();
        let second = std::future::pending::<std::io::Result<()>>();
        tokio::pin!(first, second);
        let results = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(
                create_and_observe(&client, &body, "epoch", "same-key", first.as_mut()),
                create_and_observe(&client, &body, "epoch", "same-key", second.as_mut()),
            )
        })
        .await;
        server.abort();
        let _ = server.await;
        let (first, second) = results.unwrap();
        let outcomes = [first.unwrap(), second.unwrap()];
        assert_eq!(
            outcomes
                .iter()
                .filter(|result| result.disposition == CreationDisposition::Created)
                .count(),
            1
        );
        assert_eq!(
            outcomes
                .iter()
                .filter(|result| result.disposition == CreationDisposition::Existing)
                .count(),
            1
        );
        assert!(outcomes
            .iter()
            .all(|result| result.session.id == "same-session"));
    }

    #[test]
    fn keyed_replay_does_not_read_an_obsolete_prompt_file() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("deleted-prompt.md");
        let args = parse_add(&[
            "aoe",
            "add",
            "--json",
            "--idempotency-key",
            "retry-key",
            "--structured-view",
            "--prompt-file",
            missing.to_str().unwrap(),
        ])
        .unwrap();
        let rows = vec![serde_json::from_value(serde_json::json!({
            "id": "original", "profile": "owner", "status": "idle", "view": "structured",
            "idempotency_key": "retry-key",
        }))
        .unwrap()];
        match resolve_creation(&args, &rows, "retry-key", "owner", None).unwrap() {
            CreationDecision::Existing(row) => assert_eq!(row.id, "original"),
            CreationDecision::New(_) => panic!("a known key must resolve the original session"),
        }
        assert!(resolve_creation(&args, &[], "retry-key", "owner", None).is_err());
    }

    #[test]
    fn automation_flags_validate_keys_and_refuse_interactive_json() {
        use crate::cli::Cli;
        use clap::Parser;
        assert!(
            Cli::try_parse_from(["aoe", "add", "--json", "--idempotency-key", "cos:task-1"])
                .is_ok()
        );
        assert!(Cli::try_parse_from(["aoe", "add", "--json", "--interactive"]).is_err());
        for key in [
            "".to_owned(),
            " ".to_owned(),
            "x".repeat(201),
            "line\nbreak".to_owned(),
            "é".repeat(101),
        ] {
            assert!(parse_creation_key(&key).is_err(), "{key:?}");
        }
    }

    #[test]
    fn creation_replay_keeps_exact_profile_and_json_carries_partial_success() {
        let row: SessionResponse = serde_json::from_value(serde_json::json!({
            "id": "session", "profile": "owner", "idempotency_key": "cos:task-1",
            "title": "original", "status": "stopped",
        }))
        .unwrap();
        let mut unfinished = row.clone();
        unfinished.status = "creating".into();
        assert!(existing_creation(&[unfinished], "cos:task-1", "owner").is_err());
        let rows = vec![row];
        assert_eq!(
            existing_creation(&rows, "cos:task-1", "owner")
                .unwrap()
                .unwrap()
                .id,
            "session"
        );
        assert!(existing_creation(&rows, "cos:task-1", "other").is_err());
        assert!(existing_creation(&rows, "different", "owner")
            .unwrap()
            .is_none());
        let output = serde_json::to_value(CreationJson {
            creation: CreationDisposition::Created,
            session: &rows[0],
            launch: None,
            launch_error: Some("not confirmed".into()),
        })
        .unwrap();
        assert_eq!(output["session"]["id"], "session");
        assert_eq!(output["launch_error"], "not confirmed");
        assert!(output["launch"].is_null());
    }

    /// Both hints key off the Daemon's error code, never its message text.
    #[test]
    fn typed_refusals_name_the_path_and_the_create_flag() {
        use crate::daemon::ApiErrorCode;
        let status = |code: Option<ApiErrorCode>| {
            anyhow::Error::from(DaemonClientError::Status {
                status: reqwest::StatusCode::BAD_REQUEST,
                code,
                body: String::new(),
                truncated: false,
            })
        };
        let missing = with_missing_path(status(Some(ApiErrorCode::WorkingDirMissing)), "/nope");
        assert!(missing.to_string().ends_with(": /nope"), "{missing}");
        let hinted =
            with_create_branch_hint(status(Some(ApiErrorCode::BranchNotFound)), Some("feat/x"));
        assert!(
            hinted
                .to_string()
                .ends_with("Pass -b to create branch 'feat/x'."),
            "{hinted}"
        );
        for (code, branch) in [
            (Some(ApiErrorCode::BranchNotFound), None),
            (None, Some("feat/x")),
        ] {
            let error = with_create_branch_hint(status(code), branch).to_string();
            assert!(!error.contains("-b"), "{error}");
        }
        let other = with_missing_path(status(None), "/nope").to_string();
        assert!(!other.contains("/nope"), "{other}");
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial]
    async fn post_commit_write_failure_reconciles_without_recreating() {
        use crate::server::test_support as support;
        use std::os::unix::fs::PermissionsExt;
        for fail_write in [true, false] {
            let home = tempfile::TempDir::new_in(std::fs::canonicalize("/tmp").unwrap()).unwrap();
            let _app = crate::session::test_support::isolate_app_dir_at(home.path());
            std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
            support::seed_instances_on_disk_for_test("test", Vec::new());
            let state = support::build_test_app_state_with_policy(
                Vec::new(),
                vec!["localhost".into()],
                Vec::new(),
                None,
            );
            support::refresh_canonical_metadata_for_test(&state).await;
            let creates = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let router =
                support::build_router_for_test(state.clone()).layer(axum::middleware::from_fn({
                    let creates = creates.clone();
                    let state = state.clone();
                    move |request: axum::extract::Request, next: axum::middleware::Next| {
                        let creates = creates.clone();
                        let state = state.clone();
                        async move {
                            let is_create = request.method() == axum::http::Method::POST
                                && request.uri().path() == "/api/sessions";
                            if is_create {
                                creates.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            }
                            let response = next.run(request).await;
                            if is_create {
                                assert_eq!(response.status(), axum::http::StatusCode::CONFLICT);
                                assert_eq!(
                                    response.headers()["aoe-error-code"],
                                    "create_outcome_unknown"
                                );
                                if !fail_write {
                                    *state.canonical_health.write().await =
                                        crate::daemon::RuntimeHealth::Healthy;
                                    state.runtime.publish(&state).await.unwrap();
                                }
                            }
                            response
                        }
                    }
                }));
            let socket = home.path().join("daemon.sock");
            let server = support::serve_owner_router_for_test(&socket, router).await;
            let client = crate::daemon::local_unix_client(&socket).unwrap();
            let epoch = client.runtime_info().await.unwrap().epoch;
            let key = "cli-post-commit-write-failure";
            let body: CreateSessionBody = serde_json::from_value(serde_json::json!({
                "path": home.path(), "tool": "", "profile": "test",
                "title": "post-commit", "view": "terminal",
                "cli": {}, "idempotency_key": key,
            }))
            .unwrap();
            let mut commits = state.session_service.arm_creation_commit();
            let request = tokio::spawn(async move {
                let signal = std::future::pending::<std::io::Result<()>>();
                tokio::pin!(signal);
                create_and_observe(&client, &body, &epoch, key, signal.as_mut()).await
            });
            let (id, release) =
                tokio::time::timeout(std::time::Duration::from_secs(10), commits.recv())
                    .await
                    .unwrap()
                    .unwrap();
            let storage = crate::session::Storage::open_unwatched("test").unwrap();
            let failure = fail_write.then(|| storage.fail_writes_for_test());
            let metadata = if fail_write {
                None
            } else {
                Some(state.canonical_metadata.write().await)
            };
            release.send(()).unwrap();
            let finalized = if fail_write {
                Ok(())
            } else {
                tokio::time::timeout(std::time::Duration::from_secs(10), async {
                    loop {
                        if storage.load().unwrap().iter().any(|row| {
                            row.id == id
                                && row.idempotency_key.as_deref() == Some(key)
                                && row.status == crate::session::Status::Stopped
                                && row.lifecycle_reservation.is_none()
                        }) {
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                })
                .await
            };
            if !fail_write {
                *state.canonical_health.write().await = crate::daemon::RuntimeHealth::Degraded {
                    code: crate::daemon::ReloadFailureCode::Metadata,
                    profiles: Vec::new(),
                };
            }
            drop(metadata);
            let result = tokio::time::timeout(std::time::Duration::from_secs(10), request).await;
            drop(failure);
            state.shutdown.cancel();
            server.abort();
            let _ = server.await;
            finalized.unwrap();
            let result = result.unwrap().unwrap();
            if fail_write {
                let error = result.unwrap_err();
                assert!(
                    error.to_string().contains("Creation outcome unknown"),
                    "post-commit failure must reconcile instead of reporting rejection: {error:#}"
                );
            } else {
                let created = result.expect("durably finalized creation must reconcile");
                assert_eq!(created.session.id, id);
                assert_eq!(created.disposition, CreationDisposition::Reconciled);
            }
            let rows = storage.load().unwrap();
            let matching: Vec<_> = rows
                .iter()
                .filter(|row| row.idempotency_key.as_deref() == Some(key))
                .collect();
            assert_eq!(matching.len(), 1);
            assert_eq!(creates.load(std::sync::atomic::Ordering::SeqCst), 1);
            assert_eq!(matching[0].id, id);
            assert_eq!(
                matching[0].status,
                if fail_write {
                    crate::session::Status::Creating
                } else {
                    crate::session::Status::Stopped
                }
            );
            assert_eq!(matching[0].lifecycle_reservation.is_some(), fail_write);
        }
    }

    #[tokio::test]
    async fn queued_interruption_does_not_submit_launch() {
        let submitted = std::cell::Cell::new(false);
        let (interrupt, received) = tokio::sync::oneshot::channel();
        let signal = async move {
            received.await.unwrap();
            Ok(())
        };
        tokio::pin!(signal);
        assert!(futures_util::poll!(signal.as_mut()).is_pending());
        interrupt.send(()).unwrap();
        let result = await_launch(
            async {
                submitted.set(true);
                Ok(())
            },
            signal.as_mut(),
        )
        .await;
        assert!(result.is_err());
        assert!(!submitted.get());
    }

    fn parse_add(argv: &[&str]) -> Result<super::AddArgs, clap::Error> {
        use clap::Parser;
        match crate::cli::Cli::try_parse_from(argv)?.command {
            Some(crate::cli::Commands::Add(args)) => Ok(*args),
            _ => panic!("expected an add invocation"),
        }
    }

    #[test]
    fn initial_prompt_flags_are_exclusive_and_validated_as_typed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("p.md");
        let file_arg = file.to_str().unwrap();
        assert!(parse_add(&["aoe", "add", "--prompt", "a", "--prompt-file", file_arg]).is_err());

        std::fs::write(&file, "  line one\nline two\n").unwrap();
        for (argv, expected) in [
            (vec!["aoe", "add"], Ok(None)),
            (vec!["aoe", "add", "--prompt", "  go "], Ok(Some("  go "))),
            (
                vec!["aoe", "add", "--prompt-file", file_arg],
                Ok(Some("  line one\nline two\n")),
            ),
            (
                vec!["aoe", "add", "--prompt", "  \n"],
                Err("cannot be empty"),
            ),
            (
                vec!["aoe", "add", "--prompt-file", "/nonexistent/aoe-prompt"],
                Err("Failed to read prompt file"),
            ),
            (
                vec!["aoe", "add", "--prompt-file", dir.path().to_str().unwrap()],
                Err("not a regular file"),
            ),
        ] {
            let got = super::resolve_initial_prompt(&parse_add(&argv).unwrap());
            match expected {
                Ok(text) => assert_eq!(got.unwrap().as_deref(), text, "{argv:?}"),
                Err(msg) => assert!(got.unwrap_err().to_string().contains(msg), "{argv:?}"),
            }
        }
    }

    /// A terminal first turn needs a known agent's input box, so the cases the
    /// delivery step could never type are refused before anything is created.
    #[tokio::test]
    #[serial_test::serial]
    async fn a_prompt_a_terminal_session_cannot_deliver_is_refused_up_front() {
        let _app = crate::session::test_support::isolate_app_dir();
        let project = tempfile::tempdir().unwrap();
        let path = project.path().to_str().unwrap();
        for argv in [
            // No --tool: a plain shell row.
            vec!["aoe", "add", path, "--prompt", "go"],
            // A shell named as the tool.
            vec!["aoe", "add", path, "--tool", "bash", "--prompt", "go"],
            // A command override under an agent that does have one.
            vec![
                "aoe",
                "add",
                path,
                "--tool",
                "claude",
                "--cmd-override",
                "my-agent",
                "--prompt",
                "go",
            ],
        ] {
            let err = super::run("default", parse_add(&argv).unwrap())
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains("--prompt needs an agent"), "{argv:?}: {err}");
        }
        let (rows, _) = crate::session::Storage::new_unwatched("default")
            .unwrap()
            .load_with_groups()
            .unwrap();
        assert!(rows.is_empty(), "a refused prompt stored a row");
    }

    /// The refusal is only for what cannot be delivered: a marker-carrying agent
    /// with its own binary, and the structured view, both pass.
    #[test]
    #[serial_test::serial]
    fn only_the_undeliverable_terminal_cases_are_refused() {
        let _app = crate::session::test_support::isolate_app_dir();
        let path = tempfile::tempdir().unwrap();
        let path = path.path().to_str().unwrap();
        for (argv, deliverable) in [
            (
                vec!["aoe", "add", path, "--tool", "claude", "--prompt", "go"],
                true,
            ),
            (
                vec!["aoe", "add", path, "--prompt", "go", "--structured-view"],
                true,
            ),
            (
                vec![
                    "aoe",
                    "add",
                    path,
                    "--prompt",
                    "go",
                    "--agent",
                    "claude-code",
                ],
                true,
            ),
            // An agent with no ready marker is typed into after a default wait.
            (
                vec!["aoe", "add", path, "--tool", "gemini", "--prompt", "go"],
                true,
            ),
            (vec!["aoe", "add", path, "--prompt", "go"], false),
        ] {
            let args = parse_add(&argv).unwrap();
            let structured = args.structured_view || args.agent.is_some();
            let accepted = structured || super::terminal_prompt_is_deliverable("default", &args);
            assert_eq!(accepted, deliverable, "{argv:?}");
        }
    }

    /// A configured override or custom agent replaces the program the markers
    /// came from, so the preflight refuses what the drain would refuse.
    #[test]
    #[serial_test::serial]
    fn a_configured_program_replacing_the_agent_is_refused() {
        let _app = crate::session::test_support::isolate_app_dir();
        let project = tempfile::tempdir().unwrap();
        let path = project.path().to_str().unwrap();
        let args =
            || parse_add(&["aoe", "add", path, "--tool", "claude", "--prompt", "go"]).unwrap();
        assert!(super::terminal_prompt_is_deliverable("default", &args()));

        crate::session::update_config(|config| {
            config
                .session
                .agent_command_override
                .insert("claude".to_string(), "my-agent --flag".to_string());
        })
        .unwrap();
        assert!(!super::terminal_prompt_is_deliverable("default", &args()));

        // The override naming the agent's own binary is not a replacement.
        crate::session::update_config(|config| {
            config
                .session
                .agent_command_override
                .insert("claude".to_string(), "claude".to_string());
        })
        .unwrap();
        assert!(super::terminal_prompt_is_deliverable("default", &args()));
    }

    /// A retained native session keeps its binary as a valid override while a plugin
    /// takes the agent over; any other override stays refused.
    #[test]
    #[serial_test::serial]
    fn native_binary_override_stays_deliverable_after_takeover() {
        let dir = tempfile::tempdir().unwrap();
        // Declared first so it reloads after the app directory is restored.
        let _reload = crate::plugin::ReloadRegistryOnDrop;
        let _app = crate::session::test_support::isolate_app_dir_at(dir.path());
        crate::session::test_support::install_agent_plugin(
            "aoe.claude",
            "id = \"aoe.claude\"\nname = \"Claude\"\nversion = \"2.0.0\"\n\
             api_version = 28\n[[agent_integrations]]\ntool = \"claude\"\n\
             command = \"claude-next\"\n[agent_integrations.launch]\noneshot_flag = \"-p\"\n",
        );
        assert!(crate::agents::get_agent("claude").is_none());

        let path = tempfile::tempdir().unwrap();
        let path = path.path().to_str().unwrap();
        // Both are the agent's own program; the takeover declaration carries no ready
        // marker, so that launch relies on the default wait.
        for (command, deliverable) in [("claude", true), ("claude-next", true)] {
            let args = parse_add(&[
                "aoe",
                "add",
                path,
                "--tool",
                "claude",
                "--cmd-override",
                command,
                "--prompt",
                "go",
            ])
            .unwrap();
            assert_eq!(
                super::terminal_prompt_is_deliverable("default", &args),
                deliverable,
                "{command}"
            );
        }
    }

    #[test]
    fn an_oversized_prompt_is_refused_the_same_way_inline_and_from_a_file() {
        let big = "x".repeat(super::MAX_PROMPT_BYTES + 1);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("big.md");
        std::fs::write(&file, &big).unwrap();
        for argv in [
            vec!["aoe", "add", "--prompt-file", file.to_str().unwrap()],
            vec!["aoe", "add", "--prompt", big.as_str()],
        ] {
            let err = super::resolve_initial_prompt(&parse_add(&argv).unwrap()).unwrap_err();
            assert!(
                err.to_string().contains("larger than 64 KiB"),
                "{argv:?}: {err}"
            );
        }
    }

    #[test]
    fn workspace_flags_parse_only_with_a_worktree() {
        use clap::Parser;
        for argv in [
            &["aoe", "add", ".", "--workspace"][..],
            &[
                "aoe",
                "add",
                ".",
                "-w",
                "b",
                "--workspace",
                "--no-workspace",
            ][..],
            &[
                "aoe",
                "add",
                ".",
                "-w",
                "b",
                "--workspace",
                "--generated-name",
            ][..],
            &["aoe", "add", "--scratch", "--workspace"][..],
        ] {
            assert!(crate::cli::Cli::try_parse_from(argv).is_err(), "{argv:?}");
        }
        assert!(
            crate::cli::Cli::try_parse_from(["aoe", "add", ".", "-w", "b", "--workspace"]).is_ok()
        );
    }

    #[test]
    fn no_sandbox_conflicts_with_every_sandbox_flag() {
        for flags in [&["-s"][..], &["--sandbox-image", "img"][..]] {
            let argv = [&["aoe", "add", ".", "--no-sandbox"][..], flags].concat();
            let Err(error) = parse_add(&argv) else {
                panic!("{argv:?} parsed");
            };
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::ArgumentConflict,
                "{argv:?}"
            );
        }
    }

    /// `--terminal-view` states a view, so it conflicts with the flags that ask for the
    /// structured one.
    #[test]
    fn terminal_view_conflicts_with_the_structured_flags() {
        assert!(
            parse_add(&["aoe", "add", ".", "--terminal-view"])
                .unwrap()
                .terminal_view
        );
        for argv in [
            &["aoe", "add", ".", "--terminal-view", "--structured-view"][..],
            &[
                "aoe",
                "add",
                ".",
                "--terminal-view",
                "--agent",
                "claude-code",
            ][..],
        ] {
            assert!(parse_add(argv).is_err(), "{argv:?}");
        }
    }

    #[test]
    fn reconciliation_excludes_launch_and_rollback_in_progress() {
        use crate::session::{Instance, LifecycleOperation, View};
        let mut instance = Instance::new("pending", "/tmp");
        instance
            .try_acquire_lifecycle_reservation(
                LifecycleOperation::Launch,
                Instance::LIFECYCLE_RESERVATION_TTL,
                crate::time::Timestamp::now(),
            )
            .unwrap();
        for view in [View::Terminal, View::Structured] {
            for status in [
                "creating", "starting", "deleting", "error", "unknown", "", "stopped", "running",
                "waiting", "idle",
            ] {
                for reserved in [false, true] {
                    let row: SessionResponse = serde_json::from_value(serde_json::json!({
                        "id": "pending", "view": view, "status": status,
                        "lifecycle_reservation": if reserved { instance.lifecycle_reservation.clone() } else { None },
                    })).unwrap();
                    let expected = !reserved
                        && (status == "stopped"
                            || view == View::Structured
                                && matches!(status, "running" | "waiting" | "idle"));
                    assert_eq!(
                        creation_is_final(&row),
                        expected,
                        "{view:?} {status} {reserved}"
                    );
                }
            }
        }
    }

    #[test]
    fn an_uncertain_create_is_not_reported_as_rejected() {
        use crate::daemon::ApiErrorCode;
        use reqwest::StatusCode;
        for (status, code, rejected) in [
            (StatusCode::BAD_REQUEST, None, true),
            (StatusCode::REQUEST_TIMEOUT, None, false),
            (StatusCode::INTERNAL_SERVER_ERROR, None, false),
            (
                StatusCode::CONFLICT,
                Some(ApiErrorCode::CreateOutcomeUnknown),
                false,
            ),
            (
                StatusCode::CONFLICT,
                Some(ApiErrorCode::CreationCancelled),
                true,
            ),
        ] {
            assert_eq!(
                definitive(&DaemonClientError::Status {
                    status,
                    code,
                    body: String::new(),
                    truncated: false,
                }),
                rejected
            );
        }
        assert!(!definitive(&DaemonClientError::Timeout));
        assert!(!definitive(&DaemonClientError::Transport));
    }

    #[test]
    fn explicit_hook_values_survive_daemon_dollar_expansion() {
        let entries = [
            "EMPTY=",
            "DOLLAR=$$literal",
            "DOUBLE=$$$literal",
            "TEXT=literal",
        ];
        let encoded = explicit_hook_env(&entries.map(str::to_owned));
        let decoded: Vec<_> = encoded
            .iter()
            .map(|entry| {
                let (key, value) = entry.split_once('=').unwrap();
                (
                    key,
                    crate::session::environment::resolve_env_value(value).unwrap(),
                )
            })
            .collect();
        assert_eq!(
            decoded,
            [
                ("EMPTY", String::new()),
                ("DOLLAR", "$literal".to_owned()),
                ("DOUBLE", "$$literal".to_owned()),
                ("TEXT", "literal".to_owned()),
            ]
        );
    }
}
