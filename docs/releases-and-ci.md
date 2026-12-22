# Releases and CI

How packages are built, released and kept up to date with CEF, and how CI decides what to build.

## Releases

Releases (`.github/workflows/release.yml`): bump `version` in `Cargo.toml` and in
`plugins/ghostpane/.claude-plugin/plugin.json` (CI checks they match) on a work branch, merge it to
development and then development to main (a merge commit, never squash: the branches' histories must stay
shared). Nobody tags by hand: on a push to main whose version has no tag yet, the workflow finds the newest
successful CI run (any branch, usually the merged pull request's) whose code differs only in docs
(`.github/scripts/touches-app.sh`) and publishes its packages (CI keeps them for 30 days), or builds them through
the same composite actions as CI
(`.github/actions/{linux,macos}-package`) when they're gone. It uploads a draft GitHub release with `SHA256SUMS`,
pushes the tag over SSH with a deploy key (secret `RELEASE_DEPLOY_KEY`: only admins and deploy keys may create
`v*` tags, and a personal repository's rulesets can't let GitHub Actions bypass them; nobody moves or deletes
them), publishes the release, and pushes the filled recipes to
`tothadi/homebrew-tap` (secret `HOMEBREW_TAP_TOKEN`) and `ghostpane-bin` to the AUR (secret `AUR_SSH_PRIVATE_KEY`;
skipped while unset). A push to main without a new version releases nothing. Running it by hand is a dry run that
publishes nothing. Change the package steps in the composite actions, not in the workflows, so CI keeps testing
what is released.

## The macOS package

macOS release: `cargo run -p ghostpane-macos-bundle -- --release` builds `target/package/GhostPane.app` (never
`target/bundle`, where a development MCP server may run), strips our binaries (the CEF framework comes stripped),
signs the app ad hoc (`codesign --deep -s -`, no Developer ID) and zips it with `ditto` (keeps the framework's
symlinks). The Homebrew cask and Linux formula are templates in `packaging/homebrew/`. Apple Silicon only (decided
2026-12-07): no Intel build, the cask says `depends_on arch: :arm64`.

## CEF updates

CEF updates (`.github/workflows/cef-update.yml`, Mondays and by hand): a newer `cef` crate on crates.io (its build
metadata is the CEF version; the Chromium version comes from CEF's build index) is pinned on a new branch
`chore/cef-<version>` (Cargo.toml, Cargo.lock, the version line in CLAUDE.md, the README's CEF major), pushed with the
deploy key `CEF_UPDATE_DEPLOY_KEY` (a push with `GITHUB_TOKEN` wouldn't start CI), and announced in an issue with
the compare link. A person opens the PR: one opened with `GITHUB_TOKEN` wouldn't start the required `PR source
branch` check. An existing branch means nothing to do. Every deploy key may create `v*` tags (the tag ruleset's
bypass is per actor type).

## CI

CI (`.github/workflows/ci.yml`) runs on branch pushes only. macOS runners are scarce (jobs waited 15+ minutes and
were cancelled "not acquired by Runner"), so macOS is one job (`macOS arm64`: debug app, clippy, tests, then the
release app and cask); rerun such a job (`gh run rerun ID --failed`). A merge into main or development is
compared with the head it merges (`HEAD^2`), which CI tested already (a pull request's checks are required): when
the code matches, nothing builds, except the Linux jobs on development when the merge changes the Rust cache's
key: `Swatinem/rust-cache` keys on `Cargo.lock` and the `Cargo.toml` files (and rustc) without the workspace's own
crate versions, and doesn't save a key that exists, so only then do development's caches, which new branches start
from, need a new build. `.github/scripts/deps-changed.py` compares them the same way: a dependency or CEF update
rebuilds, a release's version bump doesn't (0.3.0 and 0.4.0 restored the same key). When development moved on meanwhile, the
code differs and CI builds all.
