# Installation

**Prerequisites:** [tmux](https://github.com/tmux/tmux/wiki) 3.4 or newer. Older tmux is best effort: AoE falls back to polling instead of the live terminal stream (see [Live mode](guides/live-mode.md)). Docker (or another container runtime) is optional, for [sandboxing](guides/sandbox.md).

[Node.js](https://nodejs.org/) is needed only for:

- Structured view adapters that run on Node: 22 or newer, and 22.6 or newer for adapters that ship sources (`aoe acp doctor --fix` can download a private copy). Agents with native ACP, such as `opencode acp` and `gemini --acp`, need no adapter.
- Plugins with a Node worker.
- Building the web dashboard from source: 22.12 or newer.

Building also needs a C toolchain for native dependencies; a stock `cc` covers most platforms, and targets without pre-generated AWS-LC bindings also need CMake.

Intel macOS (`x86_64-apple-darwin`) binaries are built but not tested in CI.

## Install

```bash
# Quick install (Linux and macOS)
curl -fsSL \
  https://raw.githubusercontent.com/agent-of-empires/agent-of-empires/main/scripts/install.sh \
  | bash

# Homebrew
brew install aoe
```

## Nightly Channel

Nightly builds are daily prereleases of `main`, versioned like `1.22.2-nightly.20261108` and tagged `nightly-20261108`. The newest seven stay available. Use them to try changes before the next stable release and to report regressions early.

```bash
# Latest nightly
curl -fsSL \
  https://raw.githubusercontent.com/agent-of-empires/agent-of-empires/main/scripts/install.sh \
  | bash -s -- --channel nightly

# A specific nightly or stable release, e.g. to step back a day
curl -fsSL \
  https://raw.githubusercontent.com/agent-of-empires/agent-of-empires/main/scripts/install.sh \
  | bash -s -- --version nightly-20261107
```

On an install-script install, `aoe update` switches channels too:

```bash
aoe update --channel nightly                 # newest nightly
aoe update --version nightly-20261107        # one exact release, e.g. to step back a day
aoe update --channel stable                  # back to the newest stable
```

A nightly build's update check only offers newer nightlies. `aoe update` on a stable build mentions a newer nightly on stderr but never installs one without `--channel` or `--version`. Homebrew, Nix and Cargo installs refuse both flags.

Moving to a nightly can be one-way until the next stable release. If a nightly includes a data migration, an older stable binary refuses to start against the migrated data and says so. Stepping back to an earlier nightly has the same limit. Back up your app directory first if you need a way back.

Other install methods:

- **Nix:** `nix run github:agent-of-empires/agent-of-empires/nightly-20261108`, or `/main` for the latest commit.
- **Cargo:** `cargo install --locked --git https://github.com/agent-of-empires/agent-of-empires --tag nightly-20261108`.
- **Homebrew:** no nightly formula yet; `brew install --HEAD aoe` builds the latest `main` from source.
- **Sandbox images:** `ghcr.io/agent-of-empires/aoe-sandbox:nightly` and `aoe-dev-sandbox:nightly`.

Nix, Cargo and Homebrew `--HEAD` builds report the stable version they build on, so their update check follows the stable channel.

## Build from Source

```bash
git clone https://github.com/agent-of-empires/agent-of-empires
cd agent-of-empires && cargo build --release
```

Add `--features web` for the dashboard, which requires Node and npm. The default-enabled `vendored` feature selects OpenSSL and SQLite vendoring.

For system libraries, install `pkg-config`, libgit2 2.0.x, and OpenSSL and SQLite development packages. SQLite must provide JSON functions. Then build with vendoring disabled and system libgit2 required:

```bash
LIBGIT2_NO_VENDOR=1 cargo build --release --no-default-features --features default-plugins
```

`--no-default-features` disables all defaults; explicitly selecting `default-plugins` retains that default feature selection independently of `vendored`. Add `web` to the feature list for the dashboard. `LIBGIT2_NO_VENDOR=1` fails the build if compatible system libgit2 is unavailable, instead of falling back to a source build. Other native dependencies are unaffected, and system libgit2 may still link OpenSSL transitively. The passkey sign-in dependency also links OpenSSL, which then comes from the system.

A source build leaves the binary at `target/release/aoe`. Verify any install with `aoe --version`.

## Shared native Nix builds and retained configuration

Pin one reviewed commit of `crasiak/agent-of-empires` in the hosts' flake inputs.
Use its `packages.<system>.default` on each native builder: `aarch64-darwin`,
`x86_64-linux` and `aarch64-linux` use the same source and build recipe, not the
same binary. `aoe-with-web` is the optional dashboard variant. Evaluate and test
both selected platforms before promoting a source update.

Each Nix package includes `share/aoe/pi-integration/manifest.json` and the exact
identity and AFK assets embedded by that build. The inventory records native
binary and asset hashes plus the source revision when available. It is not a
Ledger admission, import resolver or permission to load an extension. Existing
launch, ownership, hash and full import-closure checks still apply. Ordinary Pi
uses identity-only integration by default; AFK is opt-in. Explicit `none` loads
no AoE extensions. See [Pi integration](guides/session-resume.md).

The optional `homeManagerModules.default` module puts the native package and
explicitly selected profile configurations in one Home Manager generation:

```nix
# Import aoe.homeManagerModules.default from the pinned AoE flake input.
{
  programs.aoe = {
    enable = true;
    # Select the actual app directory, not a guessed alternate namespace.
    appDirectory = ".config/agent-of-empires"; # Linux; inspect macOS's existing layout
    profiles.work.session.pi_integration = "identity";
  };
}
```

`profiles` defaults to empty, so package installation adopts no configuration.
Opting in declares exclusive ownership of those profiles' `config.toml` files
only. Their directories, sessions, credentials, databases, schema cursors and
AFK authority remain mutable and unmanaged. Keep credentials out of declarative
configuration because its contents are readable in the Nix store. Existing-file
collisions must be reviewed; the module never requests forced replacement.
Edit managed settings in Nix, not the TUI: native configuration writers can
replace their symlinks and create drift.

Retain the last verified generation and its Git/flake inputs until the next
candidate is qualified. Do not expire it or remove its roots during promotion.
A failed candidate check is not permission to activate it. Before a switch or
rollback, quiesce configuration writers through the normal lifecycle without
killing unrelated Sessions. Inspect `home-manager generations`, then run the
selected retained generation's `activate` script to restore its package and
managed configuration links. This affects the whole selected home generation,
so inspect unrelated managed-file changes too. Activation is not a transaction
across all live processes; it does not restart Sessions or daemons for you.

A package/configuration rollback is **not** a data downgrade. Do not restore
schema cursors, sessions, databases, migration evidence or active AFK ledgers.
A previous binary may safely refuse newer or incompatible state. Preserve that
refusal and use qualified recovery rather than lowering a schema number or
replaying old authority. The tarball updater does not provide this Nix
package/configuration retention contract.

## Updating

```bash
aoe update
```

`aoe update` detects how aoe was installed (Homebrew, the install script, Nix, or Cargo) and dispatches to the right mechanism. For Nix and Cargo it prints the manual command instead, since those need external tooling. A Nix profile install updates with `nix profile upgrade agent-of-empires` (see `nix profile list` for the entry name); if aoe comes from a flake input, run `nix flake update <input>` (your flake's name for aoe) and rebuild your system or home-manager configuration. In the TUI, press `u` while the update bar is visible to run the same flow, or `Ctrl+x` to dismiss the bar.

The install script and, on installs made with it, `aoe update` check the download against the SHA-256 checksum published with the release. If the checksum is missing or does not match, nothing is installed.

If you installed shell completions as a static file, regenerate it afterwards so it picks up new commands and flags; see [Shell completions](guides/shell-completions.md) for the always-fresh setup that avoids this.

If an upgrade stops at a schema or Daemon check, see [Upgrades and recovery](upgrading.md).

## Uninstalling

```bash
aoe uninstall
```

It prompts before removing the binary, the app data directory, and the tmux settings.
