# Releasing

Maintainer's guide to cutting a release. Build the bundles on the native
macOS, Windows and Ubuntu 22.04 machines, then upload them to GitHub with
SHA-256 checksums. The release workflow is manual while its runners are not
configured with the video runtime dependencies; pushing a tag does not publish.

> Machine-specific build environment (libmpv locations, the Linux Ubuntu 22.04
> rootfs, per-machine workspace paths) is documented in
> [`release-env.md`](release-env.md). Check it before building — do not guess
> the mpv paths.

## Before you tag

1. **The tree is ready.** The release contains exactly what is on `main`;
   merge anything else first.
2. **Bump the version** in the root `Cargo.toml` (`[workspace.package]
   version`). The bundle scripts read it via `cargo metadata`, so this one
   field drives every artifact name and the Info.plist version. Do not bump
   it for anything but a release (see CONTRIBUTING.md). Regenerate and commit
   `Cargo.lock` after the bump; all bundle builds use `--locked`.
3. **Finalize the CHANGELOG.** Move the `[Unreleased]` entries into a dated
   `[X.Y.Z]` section, add a fresh empty `[Unreleased]`, and update the
   compare links at the bottom of the file. The workflow's auto-generated
   release notes list commits; the CHANGELOG is the curated story.
4. **Commit** the version bump and changelog (e.g. `Bump version to 0.1.4`).

## Tag and push

Build the version being tagged on each machine. The scripts enable `video`:

- macOS: set `MPV_LIBRARY_DIR` to the libmpv link directory and
  `LUMIERE_MPV_FRAMEWORKS` to the IINA 1.5.0 `Contents/Frameworks`, then run
  `./bundle.sh`. The selected IINA runtime and its source information are
  described in `THIRD_PARTY_NOTICES.md`.
- Windows: set `MPV_LIBRARY_DIR` to a directory containing `mpv.lib` and
  `libmpv-2.dll`, then run `./bundle-windows.ps1` in PowerShell. The script
  Authenticode-signs `lumiere.exe` before zipping (self-signed `FETAG.NET`
  certificate plus a DigiCert timestamp by default; override with
  `LUMIERE_SIGN_CERT` / `LUMIERE_SIGN_TIMESTAMP`) and verifies the signature —
  see the Windows signing section below. The same Windows machine can also
  produce a per-user NSIS installer as an optional second asset — see
  "Windows per-user installer (NSIS, optional)" below.
- Ubuntu 22.04: install the libmpv development package and run
  `./bundle-linux.sh`, `./bundle-linux-deb.sh`, and
  `./bundle-linux-appimage.sh`. The portable bundles include their runtime
  libraries and Ubuntu copyright files.

Verify the assets and their checksums, then tag the committed source and upload
all assets and `SHA256SUMS.txt` to the GitHub release. Confirm the tag matches
both the workspace and application versions before publishing.

### Windows per-user installer (NSIS, optional)

An optional second Windows asset is a per-user NSIS installer that installs
into `%LOCALAPPDATA%\Programs\Lumiere` with **no admin rights** (no UAC
prompt). It complements the portable `.zip` rather than replacing it. The
script is `lumiere_installer.nsi` at the repo root; its wizard/installer icon
is `assets/lumiere.ico`.

The installer **packages the signed portable bundle** rather than rebuilding
the executable, so run `bundle-windows.ps1` first — the same step that
produces the portable `.zip`. That script builds `lumiere.exe`,
Authenticode-signs it, stages the full file set into
`dist\lumiere-v<version>-windows-x86_64\`, and (it keeps the staging
directory) zips and leaves them in place. `makensis` then packages that
staging directory, so the installer ships exactly the `.zip`'s contents with
the signed executable:

1. Portable bundle (produces the `.zip` and the signed staging directory):
   set `MPV_LIBRARY_DIR` (see `release-env.md` for the build machine's path),
   then run `./bundle-windows.ps1`.
2. Installer — run `makensis` (NSIS) from the repo root with one
   compile-time define:

   ```
   makensis /DAPP_VERSION=<version> lumiere_installer.nsi
   ```

   - `APP_VERSION` — the semver in the root `Cargo.toml`
     `[workspace.package]` `version`. It must be read the **same way
     `bundle-windows.ps1` reads it** (`cargo metadata`), so the staging
     directory name it produces (`lumiere-v<version>-windows-x86_64`) matches
     what the `.nsi` packages; the output is
     `dist\lumiere-v<version>-windows-x86_64.exe`. A mismatched version
     makes `makensis` fail to find the staging directory.

`makensis` may not be on `PATH` even when NSIS is installed (the default
install location is `C:\Program Files (x86)\NSIS`); call it by full path or
add NSIS to `PATH`.

The script is machine-neutral: it hardcodes no build-machine path, host name,
or credential — the only environment-specific input is `APP_VERSION`, passed
as a `/D` define on the command line, and every packaged file comes from the
repo-relative staging directory. Do not commit machine-local paths into the
tracked `.nsi`.

> **Executable signing.** The installer packages the staging directory's
> Authenticode-signed `lumiere.exe`, so the installed executable carries the
> same signature as the portable `.zip` (self-signed `FETAG.NET` + DigiCert
> timestamp; see the signing section). The self-signed root is not in end
> users' trust stores, so SmartScreen still shows the "unknown publisher"
> prompt — but the signature is present and verifiable, matching the `.zip`.
> If `bundle-windows.ps1` ran without a certificate or `signtool`, its staged
> exe is left unsigned (the script warns loudly) and the installer would be
> unsigned too; do not ship that.

### Manual `gh` publish notes (2026-12-02, v0.1.9)

- `SHA256SUMS.txt` is standard `sha256sum` output (hash, two spaces, bare
  filename) and must pass `sha256sum -c SHA256SUMS.txt`. Note the order:
  filename-first files are not verifiable.
- `gh release create v<ver> --draft …` attaches to the tag correctly even
  though the URL it prints may briefly say `untagged-…`; verify with
  `gh api repos/fetag/lumiere/releases --jq '.[] | {id, tag_name, draft}'`
  before going further.
- Publishing: `POST …/releases/{id}/publish` returned 404 (cause unknown,
  release and permissions were fine); `PATCH …/releases/{id}` with
  `{"draft": false}` works. Use the PATCH path.
- After any fix-and-rebuild cycle, same-version artifacts are silently
  overwritten in `dist/` and in any staging directory: re-stage every asset
  from the fresh build and re-collect all checksums; checksums from an
  earlier build of the same version are void.
- Confirm each uploaded asset's digest (`gh release view … --json assets`)
  matches the local file before publishing.

## Release workflow (not currently configured for video)

Once the native video dependencies are configured on all runners, the manual
`release.yml` workflow can be dispatched against a version tag. It contains:

1. `check-version`: tag == workspace and app versions, with a current lockfile.
2. `build-macos` (macos-latest, arm64), `build-linux` (Ubuntu 22.04 container,
   x86_64), `build-windows` (windows-latest, x86_64): each runs its bundle
   script(s) on a native runner and uploads the result. `build-linux` runs
   three — `bundle-linux.sh` (portable archive), `bundle-linux-deb.sh`
   (`.deb`) and `bundle-linux-appimage.sh` (AppImage). The AppImage script
   downloads pinned appimagetool and type 2 runtime releases, verifies their
   SHA-256 hashes, and assembles via `--appimage-extract-and-run`. CI installs
   the `.deb` dependencies and checks all three packages under Xvfb.
3. `publish`: writes `SHA256SUMS.txt` (bare filenames) and uploads everything
   via `softprops/action-gh-release`.

## Assets and platform coverage

| Asset | Contents | Coverage |
| --- | --- | --- |
| `lumiere-v<version>-macos-arm64.dmg` | `Lumiere.app` with a drag-to-Applications layout, ad-hoc signed; first launch needs the Gatekeeper exception (see README) | Apple Silicon only — Intel Macs are not targeted |
| `lumiere-v<version>-linux-x86_64.tar.gz` | portable directory: binary + `AppIcon.png`, per-user installer, desktop launcher, hicolor icon-theme entries | x86_64 Linux only |
| `lumiere-v<version>-linux-x86_64.deb` | system package: `/opt/lumiere` + a `/usr/bin` symlink, desktop launcher and hicolor icons; install with `dpkg -i` or `apt install` | x86_64 Linux (Debian family) |
| `lumiere-v<version>-linux-x86_64.AppImage` | portable executable: run directly, no install; requires system graphics libraries and FUSE (or extract-and-run) | x86_64 Linux only |
| `lumiere-v<version>-windows-x86_64.zip` | portable directory: executable (window icon compiled in, Authenticode-signed) + `AppIcon.png` for the in-window About panel | x86_64 Windows only |
| `lumiere-v<version>-windows-x86_64.exe` | per-user NSIS installer (no admin rights): packages the signed portable bundle's staging — `lumiere.exe` (Authenticode-signed), `AppIcon.png`, licenses, `mpv-windows\` and `libmpv-2.dll` — into `%LOCALAPPDATA%\Programs\Lumiere`; desktop/Start-menu shortcuts + an HKCU uninstall entry; `%APPDATA%\Lumiere` settings survive uninstall | x86_64 Windows only |

Every asset shares the prefix `lumiere-v<version>-<os>-<arch>`; only the
suffix is platform-specific (the Windows `.zip` and its optional `.exe`
NSIS installer, `.dmg`, `.tar.gz`, `.deb`, `.AppImage`). The
`.deb` and AppImage keep that shared filename even though a native apt
repository would name the package `lumiere_<version>_<dpkg-arch>.deb` — dpkg
reads the metadata inside, not the filename. Keep the shared prefix if a new
platform or architecture is added.

Linux assets are built on Ubuntu 22.04, the oldest supported Ubuntu release;
other distributions are not tested. The `.deb` declares symbol-versioned ELF
dependencies and dynamically loaded graphics libraries. The AppImage and
portable archive still depend on the system's graphics libraries and drivers.

## After the release

- **Verify on at least one real machine** per platform you can reach: unzip,
  run, open a folder. The CI builds prove packaging, not pixels.
- Checksums: users verify with `sha256sum -c SHA256SUMS.txt` (or the
  equivalent on their platform) against the file from the release page.
- **Update the AUR package** (`lumiere-bin`): bump `pkgver` and
  `sha256sums` in the AUR fork and rebuild so the signed package tracks
  the new release. Runbook:
  [`packaging/aur/lumiere-bin/README.md`](../packaging/aur/lumiere-bin/README.md).
- **Start the next cycle** by adding entries to `[Unreleased]` as work lands;
  do not let it sit empty for long — that is the release buffer.

## Signing status

- **macOS**: ad-hoc signed today, so Gatekeeper asks for an exception on
  first launch (documented in the README). `bundle.sh` notes where a
  Developer ID identity and notarization slot in when those become available.
- **Linux**: the `.deb`, AppImage and portable archive are all unsigned (Linux
  has no widely used equivalent of code-signing notarization); users install or
  run them directly.
- **Windows**: `lumiere.exe` is Authenticode-signed with the self-signed
  `FETAG.NET` certificate and a DigiCert RFC 3161 timestamp (see the Windows
  signing section below). The signature is verifiable and timestamped, but the
  self-signed root is not in end users' trust stores, so SmartScreen still
  shows an "unknown publisher" prompt on first run.

### Developer ID + notarization: current assessment

Not done, deliberately. What it would take:

1. A paid Apple Developer account and a "Developer ID Application"
   certificate installed where the bundle is built (or exported into CI
   secrets).
2. `bundle.sh` signing with that identity instead of `-` (ad-hoc), plus
   stapling or on-demand notarization via `xcrun notarytool`.
3. A CI secret for `notarytool` (Apple ID + app-specific password or keychain
   profile) and a wait-for-finish step in the release workflow.

What it would buy: first launch without any Gatekeeper exception, and no
"app is from an unidentified developer" friction for download users.

Revisit when either happens: distribution reaches people who are not you
(Gatekeeper exceptions become support traffic), or a release needs to be
installed by machines that cannot right-click (MDM-managed fleets). Until
then the ad-hoc bundle plus the documented first-launch step is the
cheapest correct behavior.

### Windows code signing: how it works

Implemented in `bundle-windows.ps1`. After staging the executable, the script
Authenticode-signs `lumiere.exe` and verifies the signature before zipping, so
a release is signed by default and the step cannot be forgotten.

- **Certificate**: the self-signed `CN=FETAG.NET` code-signing certificate in
  the current user's store is selected by subject. Override the choice with
  `LUMIERE_SIGN_CERT` (a certificate thumbprint).
- **Timestamp**: an RFC 3161 timestamp is embedded (default
  `http://timestamp.digicert.com`) so the signature stays valid past the
  certificate's expiry. Override with `LUMIERE_SIGN_TIMESTAMP`.
- **signtool**: the script finds `signtool.exe` on `PATH` or in the Windows SDK
  `bin\x64` directory (it is not on `PATH` by default).
- **Verification**: the signature is confirmed to be the primary signature, to
  belong to the expected certificate, and to carry a timestamp. Because the
  signing certificate is self-signed, `signtool verify` still reports its root
  as "not trusted" and exits non-zero — that is expected and is not treated as
  a failure.
- **Missing inputs**: if no certificate or no `signtool` is available the
  bundle is still produced, but left unsigned with a loud warning. Do not ship
  an unsigned build.

**Limitation.** The `FETAG.NET` certificate is self-signed, so the executable
carries a verifiable, timestamped signature, but Windows still shows an
"unknown publisher" / SmartScreen prompt for end users because the self-signed
root is not in their trust store. To establish real publisher trust, replace it
with a public OV or EV certificate from a CA (install it where the bundle is
built, or export it into CI secrets, and select it via `LUMIERE_SIGN_CERT`).
