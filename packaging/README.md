# Packaging

Release archives, checksums, the release manifest, the Homebrew formula, the npm packages and the PyPI wheels all come from `.github/workflows/release.yml` and the scripts here; `.github/workflows/build.yml` builds the archives for it and for the `next` builds of `main`. `install.sh` and `install.ps1` at the repository root install from the same archives.

| Path | Purpose |
|---|---|
| `scripts/package.sh` | `devlanes-VERSION-TARGET.tar.gz` and `devlanes-VERSION-TARGET-gui.tar.gz` per macOS and Linux target |
| `scripts/package.ps1` | `devlanes-VERSION-TARGET.zip` and `devlanes-VERSION-TARGET-gui.zip` per Windows target |
| `scripts/package-debug.sh` | One `devlanes-VERSION-TARGET-debug.tar.gz` per target with the binaries' debug files (CONTRIBUTING.md, "Symbolicating a report") |
| `scripts/manifest.sh` | `SHA256SUMS` and `release-manifest.json` |
| `homebrew/devlanes.rb`, `homebrew/render.sh` | Formula template and the script that fills in version and checksums |
| `npm/devlanes/`, `npm/build.sh` | Launcher package and the script that builds all npm packages |
| `pypi/build.py` | The script that builds the PyPI wheels |
| `scripts/readme.py`, `npm/notes.md`, `pypi/notes.md` | The README npm and PyPI show: the repository's `README.md` with the package's notes in it |
| `scripts/tui-web.sh` | The TUI built for the browser, as `devlanes-tui-web.tar.gz`, for the website |
| `scripts/check.sh` | Dry run of all of the above and `install.sh` against fake binaries; CI runs it |
| `scripts/check.ps1` | PSScriptAnalyzer on the PowerShell scripts, `package.ps1`, `install.ps1` in Windows PowerShell 5.1 and PowerShell 7, the npm launcher and the Windows wheel, against a fake `devlanes.exe`; CI runs it on Windows |

## Install channels

| Channel | Command |
|---|---|
| Homebrew | `brew install devlanes-run/tap/devlanes` |
| npm | `npm install -g devlanes` |
| PyPI | `uv tool install devlanes`, `pipx install devlanes` or `pip install devlanes` |
| cargo binstall | `cargo binstall --git https://github.com/devlanes-run/devlanes devlanes`, then the same with `devlanes-gui` |
| Script | `curl -fsSL https://devlanes.run/install.sh \| sh` |
| Script (Windows, PowerShell) | `irm https://devlanes.run/install.ps1 \| iex` |
| Source | `cargo install --locked --git https://github.com/devlanes-run/devlanes devlanes devlanes-hosts-helper` (Windows: `devlanes` only), then the same with `devlanes-gui` |
| Latest build of `main` | `curl -fsSL https://devlanes.run/install.sh \| sh -s -- --channel next`, or `iex "& {$(irm https://devlanes.run/install.ps1)} -Channel next"` |

Every install method except the source build installs the release archives. Homebrew has no Windows build. A `next` build updates along `next` builds: `devlanes update` and the daemon's release checks read the `next` manifest when the running version has `-next.` in it, and stable builds read the latest release's.

devlanes installs and updates to the latest release only; the scripts and `devlanes update` have no way to pick a version. Installing an older release is not recommended. If you need one, install the npm or PyPI package with that version: `npm install -g devlanes@X.Y.Z`, `uv tool install devlanes==X.Y.Z` or `pipx install devlanes==X.Y.Z`.

`devlanes uninstall` removes any of them: it stops the daemon, removes the login service and what `devlanes setup` changed, then deletes the script's files or runs the package manager's remove command (`npm uninstall -g devlanes`, `brew uninstall devlanes-run/tap/devlanes`, `cargo uninstall ...` and so on), and asks before deleting `~/.devlanes`. `install.sh --uninstall` and `install.ps1 -Uninstall` run it from the install directory.

## Next builds

`.github/workflows/next.yml` builds every commit on `main` after the CI workflow passes on it, with the same `build.yml` as releases. It runs inside that commit's CI run, called by the last `ci.yml` job, so the build and publish show in the commit's checks as `CI / next / ...`; `gh workflow run next.yml` builds the tip of `main` by hand. The version is the current one with the patch bumped and `-next.N` added, where N counts the commits since the last stable tag: after 0.3.0 that's `0.3.1-next.14`, which sorts after 0.3.0 and before any release that follows. That version is written into the build only, never committed. The archives, `SHA256SUMS`, `release-manifest.json`, the schemas and `install.sh` then replace the assets of the GitHub prerelease `next`, whose tag moves to that commit. Only `install.sh --channel next`, `install.ps1 -Channel next` and the `next` builds they install read it, the builds through `devlanes update` and the daemon's release checks: npm, PyPI, Homebrew, cargo binstall and the website stay on stable releases, and a prerelease is never GitHub's `latest`. Only the tip of `main` is built and published: CI runs can finish out of order, so a run for an older commit stops before building, and the `tip` job skips `publish` for a build that finishes after `main` moved, which then records no deployment. Builds of different commits run side by side, and publishes wait for each other. `remote connect --install` from an older `next` build fetches the `next` manifest, which only matches while that build is still the latest. Repository settings must not enable immutable releases, which forbid replacing assets. Each publish is a deployment to the `next` environment.

## Releasing

Releases come from the change files in `.sampo/changesets` (`CONTRIBUTING.md` describes them). `.github/workflows/sampo.yml` runs [Sampo's GitHub Action](https://github.com/bruits/sampo/tree/main/crates/sampo-github-action) on every push to `main`:

1. While change files are pending, it keeps the pull request "Release (main)" from the branch `release/main` up to date. That runs `sampo release`, which consumes the change files, bumps the changed crates' versions, refreshes `Cargo.lock` and writes each crate's `CHANGELOG.md`. Approve the release pull request's CI run by hand before merging it.
2. Merging it leaves no change files, so the action runs `sampo publish`. The crates inherit `publish = false`, so that publishes nothing and only tags the new devlanes version as `vX.Y.Z` (`short_tags` and `tag_unpublished` in `.sampo/config.toml`). The other crates get no tag; the `devlanes-<name>-vX.Y.Z` tags of older releases are unused. The workflow then dispatches `release.yml` on the new `vX.Y.Z` tag.

The release version is `bins/devlanes/Cargo.toml`'s. `.sampo/config.toml` keeps `devlanes`, `devlanes-hosts-helper` and `devlanes-gui` in a `fixed` group, so the shipped binaries always match; library crates report the same version through `devlanes_version::VERSION`, which reads it from `bins/devlanes/Cargo.toml`. Every other crate has its own version in a `linked` group: a change to a crate bumps it and everything that depends on it up to `devlanes`, all with the biggest bump in the release, and leaves the rest alone. After 0.4.0, a `minor` change in `devlanes-daemon` releases it, the crates that depend on it and `devlanes` as 0.5.0, while `devlanes-pki` stays at 0.3.0. The helper being in the `fixed` group also bumps `devlanes-resolver-hosts`, which depends on it, on every release. Don't edit versions by hand. Sampo applies plain SemVer, so until 1.0 a breaking change is `minor` (0.3.x to 0.4.0) and everything else `patch`. The release notes are the version's section of `bins/devlanes/CHANGELOG.md`, or GitHub's generated notes when it has none.

`release.yml` also runs for a `v*` tag pushed by hand, and checks that the tag matches the committed version. To retry a release whose dispatch never happened, run `gh workflow run release.yml --ref vX.Y.Z`. A version with a `-` suffix is a prerelease. Since a dispatched run doesn't show in the tagged commit's checks, the workflow posts a `release` commit status there: pending when it starts, then success or failure once every job finished. Its builds read the kache entries that the next builds of `main` uploaded, which use the same release profile and targets. The release itself writes nothing to the cache. It runs no tests: CI tested the release pull request and tests its merge on `main`, in a run the release doesn't wait for, so a hand-pushed tag should point at a commit whose CI passed. It runs these jobs:

| Job | Does |
|---|---|
| `build` | Runs `build.yml`. Its `build` job builds `devlanes` and `devlanes-hosts` for each macOS and Linux target, then `devlanes-gui` in a cargo invocation of its own (one invocation unifies dependency features, which would let GUI libraries into `devlanes`), fails if the tag doesn't match the committed version or if the committed config schemas differ from the generated ones, and packs the two archives. Its `build-windows` job builds `devlanes.exe` and then `devlanes-gui.exe` the same way for each Windows target, checks the schemas, runs both, fails if either imports the Visual C++ runtime (`dumpbin /dependents`), and packs the two zips with `package.ps1` |
| `tag-version` | Takes the version from the `v*` tag, refuses any other ref, and sets the `release` commit status to pending |
| `npm-preflight` | Fails when the `devlanes` package or one of its `optionalDependencies` does not exist on the npm registry, before any draft release exists |
| `tui-web` | Builds the TUI for the browser (`crates/tui-web`) with `scripts/tui-web.sh` into `devlanes-tui-web.tar.gz` |
| `release` | Writes `SHA256SUMS`, `release-manifest.json` and the formula, builds the PyPI wheels as a workflow artifact and runs `twine check` on them, copies `schema.json`, `user-schema.json`, `install.sh` and `install.ps1`, attests the archives' build provenance, and uploads everything, with the `tui-web` archive, to a draft release. A rerun refills the draft and refuses to touch a published release |
| `publish` | Publishes the draft |
| `website` | Stable versions only. Triggers a rebuild of `devlanes-run/website`, which copies `install.sh`, `install.ps1`, `schema.json` and `user-schema.json` from the latest stable release to `https://devlanes.run/install.sh`, `https://devlanes.run/install.ps1`, `https://devlanes.run/v1/schema.json` and `https://devlanes.run/v1/user-schema.json`. The same build publishes that tag's `docs/` at `https://devlanes.run/docs/`, renders the config reference from the two schemas and unpacks `devlanes-tui-web.tar.gz` for the TUI the site shows, so a docs change reaches the website with the next stable release |
| `homebrew-verify` | Stable versions only. Installs the rendered formula on macOS from the published release, then runs `brew audit` and `brew test` |
| `homebrew-publish` | Commits `Formula/devlanes.rb` to `devlanes-run/homebrew-tap`. It keeps the tap's formula when that one belongs to a newer version |
| `npm` | Builds the npm packages from the archives and publishes the platform packages, then `devlanes`. Stable versions go to the `latest` dist-tag, prereleases to `next`. Versions already on the registry are skipped |
| `pypi` | Uploads the wheels that `release` built to PyPI. Runs for stable versions and for `-alpha`, `-beta` and `-rc` prereleases. Files already on PyPI are skipped |
| `status` | Sets the `release` commit status to success, or to failure when a job failed or was cancelled |

The release stays a draft until every asset is attached because Homebrew, npm, cargo binstall, `install.sh` and `install.ps1` all download from the public release URLs, and `releases/latest` must never point at a release with missing archives. Publishing in a separate job keeps that order visible and lets a failed upload be rerun against the draft.

Each job that publishes somewhere deploys to a GitHub environment named after that place: `publish` to `github-release`, `website` to `website`, `homebrew-publish` to `homebrew`, `npm` to `npm` and `pypi` to `pypi`. `next.yml` deploys to `next`. The repository page lists the latest deployment of each, so a release that reached GitHub but not npm shows as such.

| Target | Runner | Notes |
|---|---|---|
| `aarch64-apple-darwin` | `macos-latest` | |
| `x86_64-apple-darwin` | `macos-latest` | Cross-compiled; CI does not run it |
| `x86_64-unknown-linux-gnu` | `ubuntu-22.04` | Built on 22.04 so the binary needs glibc 2.35, which Debian 12 and Ubuntu 22.04 provide |
| `aarch64-unknown-linux-gnu` | `ubuntu-22.04-arm` | Same glibc baseline |
| `x86_64-pc-windows-msvc` | `windows-latest` | Windows 11 24H2 (build 26100) or later |
| `aarch64-pc-windows-msvc` | `windows-11-arm` | Native arm64 runner, so the smoke test runs it |

Each `.tar.gz` archive holds one directory, `devlanes-VERSION-TARGET/`, with `devlanes`, `devlanes-hosts` and `LICENSE`. `package.sh` fixes owners, file order and times (`SOURCE_DATE_EPOCH`, else the last commit's time) and writes gzip without a timestamp, so the same binaries give the same archive. Both binaries stay side by side in every package because `devlanes setup` copies the `devlanes-hosts` found next to `devlanes` into `/usr/local/libexec`. That installer also requires a release build: `devlanes-hosts version` must report `build=release`, which the `build` job checks on the natively built targets.

Each target also gets a GUI archive, `devlanes-VERSION-TARGET-gui.tar.gz` (`.zip` on Windows), with `devlanes-gui` (`devlanes-gui.exe`) and `LICENSE` under the same `devlanes-VERSION-TARGET/` directory. `devlanes` finds `devlanes-gui` in its own directory, so every channel installs the two side by side. It is an archive of its own because every released `devlanes update`, `install.sh`, `install.ps1` and PyPI build checks the main archive's exact entries and would refuse a third binary there. Its name puts `-gui` after the target, like `-debug`, because the released checksum parsers take the first `SHA256SUMS` line ending in `-TARGET.tar.gz` or `-TARGET.zip` and read the text between `devlanes-` and the target as the version: a name starting `devlanes-gui-` would fail them. With this name, an older `devlanes update`, `install.sh` or `install.ps1` skips the GUI archive and installs `devlanes` as before; the current ones read the GUI line by its full name, check its checksum and entries without ever running `devlanes-gui` (it may need system libraries the machine lacks, which must not block an install), and install a release without one (any release before `devlanes-gui`) without it. A script install at the latest release that has no `devlanes-gui` (one an older updater installed, or an update that stopped between two renames) gets only `devlanes-gui` from that same release with the next `devlanes update`, which then prints `installed devlanes-gui VERSION at PATH` (a `gui` field in JSON); when it cannot, it says why on stderr (naming the install script's command when this user cannot write the directory, with sudo allowed for `install.sh`) and still exits with 0. It checks again once it holds the update lock, so an install that ran meanwhile is never overwritten. All three installers put the helpers in place before `devlanes`, and when one rename fails they put back the files already replaced. The GUI archives are in `SHA256SUMS` after the Windows zips and stay out of `release-manifest.json`, whose artifacts older clients' SSH bootstrap reads by OS and architecture. `devlanes-gui version` prints `devlanes-gui VERSION build=release`, which the `build` jobs check. On Linux `devlanes-gui` links `libpixman-1` and `libxkbcommon` (the GUI host's compositor) and `devlanes` links neither: the Linux `build` jobs install their development packages, which also gives their smoke test the libraries, and the Homebrew formula's test runs `devlanes-gui` on macOS only and just checks it is there on Linux, where a machine may lack them.

Each Windows `.zip` archive holds the same directory with `devlanes.exe` and `LICENSE`, and nothing else: `devlanes-hosts` is Unix-only, `daemon install` starts `devlanes.exe daemon run` itself (its manifest keeps a console from opening at logon), and hostnames need no helper on Windows. `.cargo/config.toml` links the C runtime statically, so the executable runs without the Visual C++ Redistributable; `build-windows` checks its imports. `package.ps1` writes the entries in ordinal order with a fixed time (`SOURCE_DATE_EPOCH`, else the last commit's time), so the same binary gives the same zip with the same PowerShell (Windows PowerShell 5.1 and PowerShell 7 ship different zlib builds; the release uses PowerShell 7). The zips are listed in `SHA256SUMS` after the `.tar.gz` archives, and `release-manifest.json` stays Unix-only. The Windows executables are not signed yet.

Every target also gets `devlanes-VERSION-TARGET-debug.tar.gz`, from the same job as its archive: `build.yml` builds with line tables (`CARGO_PROFILE_RELEASE_DEBUG=line-tables-only`) and keeps them out of the shipped binaries. On macOS rustc writes `.dSYM` bundles with dsymutil and then strips; on Linux the binaries are linked unstripped and `objcopy` moves the DWARF into `.debug` files and leaves a debug link; on Windows the linker writes `devlanes.pdb` and `devlanes_gui.pdb` either way. The job fails when a debug file's UUID, build ID or PDB signature doesn't match the binary. The debug archives come after the installable archives in `SHA256SUMS`, and the `-debug` after the target keeps the installers, which take the line ending in `-TARGET.tar.gz` or `-TARGET.zip`, from picking them.

`devlanes daemon install` writes the install's stable path into the launchd or systemd service (the HKCU Run key on Windows): `<prefix>/opt/devlanes/bin/devlanes` for Homebrew rather than the Cellar directory, which names the version, and the global `node_modules/devlanes` link for pnpm, so the service keeps working after an update. A `pip install` into a virtual environment ties the service to that environment.

## Verifying a download

Every archive has a build provenance attestation from the `release` job. With the GitHub CLI:

```sh
gh attestation verify devlanes-0.1.0-aarch64-apple-darwin.tar.gz --repo devlanes-run/devlanes
gh attestation verify devlanes-0.1.0-x86_64-pc-windows-msvc.zip --repo devlanes-run/devlanes
```

## Credentials

`sampo.yml` only uses the workflow's `GITHUB_TOKEN`. GitHub starts no workflows for what that token pushes, which is why the job dispatches `release.yml` itself and why CI on the release pull request waits for someone to approve the runs.

`homebrew-publish` pushes to the tap with the repository secret `HOMEBREW_TAP_TOKEN`, a fine-grained token with Contents read and write on `devlanes-run/homebrew-tap` only. It expires on the date set when it was created; replace the secret before then. `website` sends its dispatch with `WEBSITE_DISPATCH_TOKEN`, a fine-grained token with Contents write on `devlanes-run/website` only.

The `npm` job has no npm secret. Each package (`devlanes` and the `@devlanes/*` platform packages) trusts `devlanes-run/devlanes`, workflow `release.yml`, environment `npm`, so npm exchanges the job's OIDC token for a short-lived publish token and adds provenance. Renaming `release.yml` or the job's environment breaks publishing until each package's trusted publisher names the new one. The `0.0.0` versions of the `@devlanes/*` packages are empty placeholders; the launcher pins its optional dependencies to its own version, so nothing installs them.

A trusted publisher can only be configured on a package that exists, so a new platform package is created by hand once: publish a `0.0.0` placeholder as its owner, then add the trusted publisher above, before the first release that lists it in `optionalDependencies`. `npm-preflight` stops a tag before a draft release is created when any listed package is missing from the registry.

The `pypi` job has no PyPI secret either. The `devlanes` project on PyPI trusts `devlanes-run/devlanes`, workflow `release.yml`, environment `pypi`, and `pypa/gh-action-pypi-publish` adds PEP 740 attestations. The same renaming rule applies. Version `0.0.0` on PyPI is a placeholder that reserved the name; yank it once a real release is there, or pip falls back to it on platforms that have no wheel.

## Release manifest

`release-manifest.json` has this shape:

```json
{
  "version": "0.1.0",
  "artifacts": [
    {
      "os": "linux",
      "arch": "x86_64",
      "url": "https://github.com/devlanes-run/devlanes/releases/download/v0.1.0/devlanes-0.1.0-x86_64-unknown-linux-gnu.tar.gz",
      "sha256": "<64 lowercase hex digits>",
      "format": { "kind": "tar_gz", "member": "devlanes-0.1.0-x86_64-unknown-linux-gnu/devlanes" }
    }
  ]
}
```

A binary cannot embed the checksums of its own release archives, because they are computed after it is built, so the manifest is a release asset. The daemon's update check reads only the `version` of `releases/latest/download/release-manifest.json`. Older releases with `remote connect --install` read the manifest of their own version (`releases/download/vVERSION/release-manifest.json`, or the `next` one for a build of `main`) to install devlanes on a box. Keep publishing it in this shape so that still works.

## crates.io and cargo binstall

devlanes is not published to crates.io. Every workspace crate sets `publish = false`, and the binary depends on the workspace's `devlanes-*` path crates, which crates.io would require to be published too.

`cargo binstall --git` skips crates.io: it clones the repository, reads `[package.metadata.binstall]` from the crate's manifest and downloads the release archive for the host target. `bins/devlanes/Cargo.toml`, `crates/hosts-helper/Cargo.toml` and `bins/devlanes-gui/Cargo.toml` carry that metadata, so:

```sh
cargo binstall --git https://github.com/devlanes-run/devlanes devlanes
cargo binstall --git https://github.com/devlanes-run/devlanes devlanes-hosts-helper
cargo binstall --git https://github.com/devlanes-run/devlanes devlanes-gui
```

On Windows the overrides for `x86_64-pc-windows-msvc` and `aarch64-pc-windows-msvc` point `devlanes` and `devlanes-gui` at their `.zip` archives (exact targets, because older binstall versions do not read `cfg()` override keys), and `devlanes-hosts-helper` disables every strategy there, since it is Unix-only. `devlanes-gui` downloads the GUI archive.

For cargo installs `devlanes update` names the command to run: `devlanes` (and `devlanes-hosts-helper`) first, then `devlanes-gui` in a cargo command of its own, so a `devlanes-gui` that fails to build leaves `devlanes` updated and only that second command fails. `devlanes uninstall` names `devlanes-gui` in `cargo uninstall` only when it sits next to `devlanes`, since cargo fails on a package it never installed.

binstall accepts only one crate per `--git` invocation and always clones the default branch: it has no option for a tag, so it installs the release whose version is in `main`'s `Cargo.toml`. The metadata disables the third-party quick-install source. When no archive matches the host or that version, for example right after a version bump and before its tag is released, binstall falls back to compiling the crate from the clone. To install a given release, use the npm or PyPI package with that version, or build that tag from source:

```sh
cargo install --locked --git https://github.com/devlanes-run/devlanes --tag v0.1.0 devlanes devlanes-hosts-helper
```

## install.sh

`install.sh` picks the archive for the host (macOS or Linux, arm64 or x86_64; an arm64 Mac under Rosetta gets the arm64 build), reads `SHA256SUMS` from the latest stable release, or from the `next` prerelease with `-c` or `--channel next` (`--channel stable` is the default), checks the archive's SHA-256 and its exact entries, does the same for the GUI archive when `SHA256SUMS` lists one, and copies `devlanes-hosts`, `devlanes-gui` and then `devlanes` to `--dir` (default `~/.local/bin`). `DEVLANES_INSTALL_DIR` stands in for `--dir` when it isn't given. `-v`, `--version` and a non-empty `DEVLANES_VERSION` fail with a line saying devlanes installs only the latest release and naming the npm and PyPI commands for a given one. When that directory already holds a `devlanes` whose `devlanes update --help` succeeds, in a directory this user can write to, the script runs `devlanes update --yes` from it, with `/dev/tty` as its input when there is one, and exits with its status; a `devlanes` from before `devlanes update` is replaced by the script's own install. With `--channel next` it never hands off and installs over that `devlanes` itself, since `devlanes update` follows the channel of the build it runs. When the first `devlanes` on `PATH`, symlinks followed, lies under `/Cellar/devlanes/`, `node_modules`, `/uv/tools/`, `/pipx/venvs/` or `.cargo/bin`, or is a script that names `node_modules` or `.pnpm` (pnpm's shim), it stops and names that path, since `devlanes update` updates that install and a copy here would shadow it or be shadowed; `--force` installs anyway. After installing, when `devlanes daemon status` succeeds, it runs `devlanes update --finish` from the new binary, which restarts the daemon into it, whichever release that daemon runs. When the directory is not writable it stops, unless `DEVLANES_INSTALL_SUDO=1` allows sudo. Downloads use HTTPS with TLS 1.2 or later only. It refuses musl systems and does not edit shell profiles. `DEVLANES_INSTALL_BASE_URL` points it at a local directory of fake releases for testing. `--uninstall` runs `devlanes uninstall` from that directory, with `/dev/tty` as its input so it can ask under `curl | sh`; without `--dir` and `DEVLANES_INSTALL_DIR` it falls back to the `devlanes` on `PATH`. When there is no `devlanes` to run, it deletes `devlanes-hosts` and `devlanes-gui` from the directory and prints where the data stays. `https://devlanes.run/install.sh` serves the copy attached to the latest stable release, so changes on `main` reach users with the next release.

## install.ps1

`install.ps1` is the Windows counterpart, for Windows PowerShell 5.1 and PowerShell 7:

```powershell
irm https://devlanes.run/install.ps1 | iex
```

It installs the latest stable release, or with `-Channel next` the latest build of `main` from the `next` prerelease. Its options are `-Channel stable|next`, `-Dir DIR`, `-Force` and `-Uninstall`, passed by wrapping the downloaded text in a script block, `iex "& {$(irm https://devlanes.run/install.ps1)} -Channel next"`, since `irm | iex` passes no arguments; `& ([scriptblock]::Create((irm ...))) -Dir D:\tools\devlanes` works too. The script forwards `@args` to its inner block, which declares the parameters and refuses any other option, so no form leaves them in the caller's session. `-Version` (or a prefix of it) and a non-empty `DEVLANES_VERSION` fail with the same line as in `install.sh`. Like `install.sh`, it runs `devlanes update --yes` from a `devlanes.exe` already in the directory whose `devlanes update --help` succeeds, unless this user cannot write to the directory or `-Channel next` is given. It stops when the first `devlanes` on `PATH` lies under `\npm\`, `\pnpm\`, `\.bun\`, `\Yarn\bin\`, `node_modules`, `\uv\tools\`, `\uv\data\tools\`, `\pipx\venvs\` or `.cargo\bin`, sits in a pipx environment (`pipx_metadata.json`), or is the copy uv or pipx made in their bin directory (a uv receipt lists it, or the pipx environment holds the same file), unless `-Force` is given. After installing, when `devlanes daemon status` succeeds, it runs `devlanes update --finish`. It stops with a hint about antivirus software when Windows refuses to run the new `devlanes.exe`, or when the file is gone right after it is extracted or 2 seconds after that run. The delegated update's exit code ends a file run (`exit`); under `iex`, where `exit` would close the window, a failure throws and `$LASTEXITCODE` keeps the code. Without options it reads the same `DEVLANES_INSTALL_DIR` and `DEVLANES_INSTALL_BASE_URL` variables as `install.sh`; `DEVLANES_INSTALL_SUDO` has no Windows meaning. It refuses Windows builds below 26100 (`CurrentBuildNumber` in the registry), picks the target from the machine's architecture (the registry's machine `PROCESSOR_ARCHITECTURE`, so x64 PowerShell emulated on an arm64 machine still gets the arm64 build), checks the zip and, when `SHA256SUMS` lists one, the GUI zip against `SHA256SUMS` and their exact entries, and installs `devlanes-gui.exe` and then `devlanes.exe` to `DEVLANES_INSTALL_DIR` (default `%LOCALAPPDATA%\Programs\devlanes`). Each new file is extracted next to the old one first; a `devlanes.exe` or `devlanes-gui.exe` that is running (usually the daemon) is renamed to `NAME.old-TIMESTAMP` and keeps running, since Windows allows renaming but not replacing a running executable. The script never stops the daemon itself; `devlanes update --finish` (or `devlanes daemon restart` when no daemon answered) switches to the new version, and `devlanes doctor` (or the next `install.ps1` run) deletes old copies that nothing runs any more. Unlike `install.sh` it puts the directory first in the user `PATH`, keeping the value's registry type (`REG_EXPAND_SZ` entries such as `%USERPROFILE%\bin` keep working), and notifies running programs with `WM_SETTINGCHANGE`; the current session's `PATH` gains it too. The body runs in its own script block, so `irm | iex` leaves no variables or functions in the caller's session, and failures throw instead of calling `exit`, which would close the window. Only HTTPS is accepted, plus `file://` when `DEVLANES_INSTALL_BASE_URL` is set. `-Uninstall` runs `devlanes uninstall` from the directory (or, without `-Dir` and `DEVLANES_INSTALL_DIR`, the `devlanes.exe` on `PATH`) in the same console; when there is none, it deletes `devlanes-gui.exe`, the `devlanes.exe.old-*` and `devlanes-gui.exe.old-*` copies, the directory once empty and its user `PATH` entry, and prints where the data stays. Every release attaches the script, and `releases/latest/download/install.ps1` serves the latest stable release's copy.

## Package READMEs

The npm and PyPI pages show the repository's `README.md`, so they change with it. `scripts/readme.py NOTES_FILE` prints that README with the package's own section, `npm/notes.md` or `pypi/notes.md`, placed before `## Contributing`; `npm/build.sh` writes the result as the launcher's `README.md` and `pypi/build.py` as the wheels' description. Each `@devlanes/<platform>-<arch>` package gets two lines that point at `devlanes`.

Both registries render the text away from the repository, where a relative link or image leads nowhere, so every link and image in `README.md` and in the notes is an absolute URL, such as `https://github.com/devlanes-run/devlanes/blob/main/CONTRIBUTING.md`, and `readme.py` fails the build on one that is not. A README change reaches npm and PyPI with the next release that publishes there.

## npm

The `devlanes` package follows the esbuild layout. Its `bin` entry is `bin/devlanes`, a Node launcher, and it lists one optional dependency per platform: `@devlanes/darwin-arm64`, `@devlanes/darwin-x64`, `@devlanes/linux-arm64`, `@devlanes/linux-x64`, `@devlanes/win32-arm64`, `@devlanes/win32-x64`. Each platform package declares `os` and `cpu` (and `libc: glibc` on Linux), so npm installs only the matching one. Each holds `bin/devlanes`, `bin/devlanes-hosts` and `bin/devlanes-gui` from the target's two archives; the Windows packages hold `bin/devlanes.exe` and `bin/devlanes-gui.exe`, which the launcher's `devlanes.exe` finds next to itself.

The postinstall script `install.js` resolves the platform package from the `devlanes` package directory (which also finds it through pnpm's symlinks) and puts its `devlanes-hosts`, `devlanes-gui` and `devlanes` into `devlanes/bin/`, replacing the launcher. Each file is hard-linked (copied when that fails) to a temporary name in `bin/`, must report `<name> <package version>` as its first two words (`devlanes --version`, `devlanes-hosts version`; `devlanes-gui` is not run, since it may need system libraries the machine lacks), and is then renamed over the target, so a reinstall or update never leaves a half-written file and never writes into a file pnpm shares with its store. npm, pnpm and Bun then run the binary directly. `devlanes-hosts` and `devlanes-gui` have to move too: the package manager's bin link resolves to `devlanes/bin/devlanes`, and `devlanes` looks for them next to the running executable and next to its resolved path, neither of which is the platform package. A symlink into the platform package would also resolve, but its relative target depends on the package manager's layout.

Any failure prints one line and keeps the launcher; the install still succeeds. The script does nothing on Windows and under Yarn: Plug'n'Play keeps packages in zip archives, and Yarn may rerun install scripts in a `node_modules` shared between platforms. Without the script (`--ignore-scripts`, or npm 12, pnpm and Bun, which run dependency scripts only when allowed) the launcher resolves the platform package, runs its `bin/devlanes` with inherited stdio and exits with the binary's status. SIGINT and SIGQUIT reach the binary from the terminal's process group; the launcher forwards SIGTERM and SIGHUP. On Windows the launcher, which npm's `devlanes.cmd` and `devlanes.ps1` shims run with Node, always runs `bin/devlanes.exe` from the platform package. Ctrl-C, Ctrl-Break and closing the console reach the binary through the shared console, so the launcher ignores SIGINT, SIGBREAK and SIGHUP and exits with the binary's exit code. An update through npm replaces that `devlanes.exe`, which Windows refuses while a process runs from it unless the file has a second hard link; the daemon, the TUI and `devlanes update` keep one in `~/.devlanes/run/exe/` while they run; when the link can't be made, `devlanes update` says to run `devlanes daemon stop` first.

`npm/build.sh VERSION DIST_DIR OUT_DIR` extracts the main and GUI release archives (the `.zip` ones with `unzip`) into `OUT_DIR/devlanes-<os>-<cpu>/` and writes `OUT_DIR/devlanes/` with the version filled in, the README from `scripts/readme.py` and the schemas copied in; it needs `python3` for the README. `scripts/check.sh` installs the packed tarballs into temporary prefixes with npm and checks that the bin is the binary after postinstall and the launcher with `--ignore-scripts`.

## PyPI

The `devlanes` project on PyPI has one wheel per target and no source distribution, so pip, uv and pipx install the release binaries and nothing else:

| Target | Wheel tag |
|---|---|
| `aarch64-apple-darwin` | `py3-none-macosx_11_0_arm64` |
| `x86_64-apple-darwin` | `py3-none-macosx_10_12_x86_64` |
| `aarch64-unknown-linux-gnu` | `py3-none-manylinux_2_35_aarch64` |
| `x86_64-unknown-linux-gnu` | `py3-none-manylinux_2_35_x86_64` |
| `x86_64-pc-windows-msvc` | `py3-none-win_amd64` |
| `aarch64-pc-windows-msvc` | `py3-none-win_arm64` |

The macOS tags are Rust's default deployment targets, and the Linux ones are the glibc 2.35 baseline of the build runners. A platform without a wheel, such as Linux with musl, gets "no matching distribution" instead of a source build. A wheel holds the binaries of the target's two archives under `devlanes-VERSION.data/scripts/`, which installers copy into the environment's `bin` directory (`Scripts` on Windows), so `devlanes-hosts` and `devlanes-gui` end up next to `devlanes`, where it looks for them. On macOS and Linux, uv and pipx link their `bin` entries to the tool environment. On Windows, uv copies `devlanes.exe` into its bin directory, and the update notice finds the install through uv's receipt for the tool.

PyPI versions follow PEP 440, so `pypi/build.py` maps the release version: `X.Y.Z` stays, `-alpha.N`, `-beta.N` and `-rc.N` become `aN`, `bN` and `rcN`, and a suffix without a number counts as 0 (so `-rc.0` is refused). A prerelease with another suffix skips the `pypi` job, and a stable version that fails the mapping fails the `release` job. Once a stable version is on PyPI, pip and uv only install prereleases when asked to, for example `pip install --pre devlanes`. `devlanes --version` keeps the SemVer spelling.

`pypi/build.py VERSION DIST_DIR OUT_DIR` reads the binaries straight from the release archives and keeps their timestamps, so the same archives give the same wheels. `pypi/build.py --pep440 VERSION` prints the mapped version. `scripts/check.sh` checks the mapping, the entries and `RECORD` of every wheel, and installs the host's wheel into a venv; `scripts/check.ps1` builds the wheels and installs the Windows one into a venv.

## JSON Schemas

`crates/config/schema.json` and `crates/config/user-schema.json` are generated by `cargo build -p devlanes` and kept in Git. The project schema includes the registered preset options. Config tests reject stale generated files. Their `$id`s are `https://devlanes.run/v1/schema.json` and `https://devlanes.run/v1/user-schema.json`, the URLs that serve them. They ship in:

- every GitHub release, as `schema.json` and `user-schema.json`;
- the website, which serves the latest stable release's copies at their `$id`s. The `v1` path is fixed on the website, not derived from the release version;
- the `devlanes` npm package root, exported as `devlanes/schema.json` and `devlanes/user-schema.json`, so a project with devlanes installed can start `devlanes.yaml` with `# yaml-language-server: $schema=./node_modules/devlanes/schema.json`.
