# Changelog

All notable changes to Lumiere are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.11] - 2026-12-25

### Added

- **Localization**: the menu bar, dialogs and status messages now follow the
  system locale — Traditional Chinese, Japanese, Spanish, Korean, German,
  French, Brazilian Portuguese (`pt-BR`), Arabic, Hindi and Indonesian,
  falling back to English for any other locale. Folder and file names are
  left as-is.

### Changed

- The macOS release asset is now a `.dmg` disk image with a
  drag-to-Applications layout instead of a `.zip` archive; first-launch
  Gatekeeper behaviour is unchanged (the app remains ad-hoc signed).
- Session state (window geometry, browsing preferences, pinned and recent
  folders) is written once when the window closes instead of after every
  change; a crash resets to the last clean exit.

### Fixed

- **Windows**: the window no longer opens on a monitor that has been
  unplugged — the remembered position is checked against the current
  displays before it is restored, the geometry test macOS already had.
- Window positions snapped to a screen edge (`x` = 0) are stored again,
  and full screen or maximize no longer overwrite the stored window
  geometry.

## [0.1.10] - 2026-12-20


### Added

- **Windows and Linux keyboard conventions** next to the `⌘`-derived menu
  shortcuts: F5 reloads the folder (Ctrl+R stays bound), Ctrl+Up and Alt+Up
  walk up one level, Alt+Left and Alt+Right walk folder history (Back /
  Forward, also in the Go menu), Alt+Enter shows the inspector (the file
  managers' properties key, next to Ctrl+I), Ctrl+W and Ctrl+Q close the
  window (the in-window menu's Quit key), and F11 toggles full screen.
- **Go menu navigation rows now show their keys** on Windows and Linux:
  Back / Forward read `Alt+←` / `Alt+→`, and First / Previous / Next / Last
  Image read `Home` / `Page Up` / `Page Down` / `End`, so the shortcuts are
  discoverable from the menu itself.

## [0.1.9] - 2026-12-02

### Changed

- **Faster startup**: system and CJK fonts now load on a background thread
  and hot-swap in after the first frame; the `.glb` thumbnail renderer
  initializes its wgpu device lazily on first 3D model cache miss;
  launching directly on an image file enters the viewer and begins decoding
  immediately without waiting for the folder scan; and thumbnail-cache
  pruning runs off the startup path.
- **Faster image loading**:
  - Replaced scalar downscaling with SIMD-accelerated `fast_image_resize`
    (NEON/AVX2), and moved downscaling plus alpha premultiplication onto
    the decode worker threads so the UI thread only uploads ready textures.
  - Opaque formats (JPEG, RGB PNG, BMP, etc.) are marked premultiplied
    directly without a per-pixel conversion pass.
  - Raster decodes read each file once for format sniffing, dimension
    checks, EXIF orientation, and pixel decoding instead of opening it
    three times.
  - Thumbnails and previews decode straight at their target size (ImageIO
    thumbnail API on macOS for small sizes; single-open decode + SIMD
    resize for screen LOD), and persist to a header+raw `.lthumb` disk
    cache (~5× faster read/write than PNG, backward-compatible with
    existing `.png` cache files).
  - Eliminated the 40 ms UI polling delay: decode workers, 3D thumbnail
    renders, and background directory scans now wake the UI immediately on
    completion.
- **Instant image switching (3-tier LOD & directional prefetch)**:
  - Tier 0 (0 ms first paint): already-cached thumbnails/previews render
    immediately as a stand-in while the full image decodes.
  - Tier 1 (screen-resolution LOD): fitted full-screen images decode at
    physical canvas resolution (1536–3072 px) instead of uploading 108 MB
    6000 px textures; paired with a 384 MB / 24-image full cache budget,
    15–20 images stay resident in GPU memory for instant switching.
  - Tier 2 (on-demand zoom upgrade): zooming past the screen-LOD
    resolution seamlessly upgrades the texture in the background up to the
    6000 px cap.
  - Direction-aware multi-step prefetch (`+1, +2, +3, -1`) with a 256 MB
    memory-budgeted parallel decode gate (up to 8 worker threads),
    per-frame GPU upload pacing that prioritizes the currently displayed
    image, and visible-slice grid layout in the browser (eliminating full
    folder `Vec` clones every frame).

## [0.1.8] - 2026-11-15

### Added

- File Types section in Settings: bind the operating system's default
  handler for a group of formats (JPEG, PNG, HEIC/HEIF, camera RAW, video,
  3D models, and more) with per-group toggles on all three platforms —
  macOS LaunchServices, the per-user Windows registry, and freedesktop
  `mimeapps.list` on Linux. The OS's current state is the source of truth,
  so the toggles always reflect what the system actually resolves.
- View PAM, DDS, HDR, Farbfeld and OpenEXR images.

### Changed

- The Windows release bundle (`bundle-windows.ps1`) now Authenticode-signs `lumiere.exe` with the `FETAG.NET` code-signing certificate and a DigiCert timestamp before zipping, and verifies the signature (the self-signed root "not trusted" note from `signtool verify` is expected). Set `LUMIERE_SIGN_CERT` / `LUMIERE_SIGN_TIMESTAMP` to override the certificate and timestamp server. The 0.1.7 Windows asset was re-published with this signature.
- Keyboard shortcuts follow each platform's conventions.
- Neighbour prefetches wait until the image is displayed, and stale decode work is dropped on navigation.
- The macOS About panel artwork is embedded in the binary.

### Security

- Hardened cross-platform attack surfaces.

### Fixed

- The Linux `.deb` launcher resolves its own install location, so the
  package works from an extracted copy as well as the installed
  `/opt/lumiere`.

## [0.1.7] - 2026-11-10

### Added

- Experimental GLB 3D model viewer: open `.glb` files and orbit with the mouse or the WASD keys, zoom with the scroll wheel, and reset the view with a double-click; wireframe and auto-rotate toggles. Model thumbnails are rendered on the GPU.
- Release bundles now include the `models` feature. Compressed (Draco / meshopt) models are rejected with a clear "not supported" message instead of failing to load.

## [0.1.6] - 2026-10-31

### Added

- View SVG images, with resolution-aware rendering when zooming.
- Play animated GIFs in the viewer, including pause/resume and bounded streaming decoding.
- Add experimental MP4 and AVI playback with audio, play/pause and seeking via libmpv. Release bundles include the video feature; video thumbnails are placeholders.

### Fixed

- Preserve fractional SVG dimensions to avoid clipping the right and bottom edges.
- Keep video Play/Pause buttons at a fixed width and restart playback from the beginning at end of file.
- Draw menu checkmarks without relying on font glyphs and right-align shortcuts on Windows and Linux.

## [0.1.5] - 2026-10-30

### Added

- Watch the open folder for external additions, removals and renames.
- Move items to the Trash with Delete or Backspace, with a viewer toolbar button.
- Use the native Windows folder picker for opening folders and choosing transfer destinations.

### Changed

- Trash operations run in the background and select the next image immediately.
- Show platform-appropriate shortcut labels on Windows and Linux.

### Fixed

- Restore failed Trash items to the listing and preserve failure notices while operations are queued.
- Render Chinese filenames on Windows using installed system fonts.
- Show the embedded application icon in the About dialog without external files.
- Fix `install.sh` bundle location and Homebrew rustup detection.

## [0.1.4] - 2026-10-28

### Added

- Portable Windows x86_64 build via `bundle-windows.ps1`: the window icon is
  compiled into the executable, and the `AppIcon.png` beside it feeds the
  in-window About panel.
- Automated GitHub Releases: pushing a version tag now publishes macOS (arm64),
  Linux (x86_64) and Windows (x86_64) archives with SHA-256 checksums, built on
  native runners without cross-compilation.
- Declared the minimum supported Rust version (1.91) in the workspace manifest
  and added a CI job that checks the whole workspace against it on every push.
- A contributor architecture guide (`docs/architecture.md`): what each crate
  owns, how an image flows from disk to screen, and step-by-step checklists for
  adding an image format or a menu command.
- A release maintainer's guide (`docs/release.md`): the tag-driven pipeline,
  the asset naming scheme, post-release verification, and the current signing
  status.
- A Traditional Chinese README (`README.zh-TW.md`).
- Linux `.deb` and AppImage packages: `bundle-linux-deb.sh` builds a system
  package (installs to `/opt/lumiere` with a `/usr/bin` symlink, a desktop
  launcher and hicolor icons) and `bundle-linux-appimage.sh` builds a portable
  AppImage. The release workflow now publishes both alongside the portable
  archive, all sharing the `lumiere-v<version>-linux-x86_64` filename prefix.
- First-launch Gatekeeper instructions for macOS in the README (the ad-hoc-signed
  bundle needs a one-time exception), with a Developer ID / notarization
  assessment in the release guide.

### Changed

- Windows executables include a multi-size application icon for File Explorer.
- Linux release packages are built and smoke-tested on Ubuntu 22.04, the
  minimum supported Ubuntu version; the `.deb` declares runtime dependencies.
- AppImage tooling and runtime downloads use pinned versions and verified
  SHA-256 hashes. The AppImage includes the About panel artwork.
- All workspace packages inherit the release version; release checks verify
  the app version and lockfile before building.
- The README's Linux section now documents all three distribution formats
  (`.deb`, AppImage, and the portable archive).
- macOS bundles are packaged as a consistently named distributable zip
  (`lumiere-v<version>-macos-<arch>.zip`), matching the Linux and Windows
  naming scheme.
- Documented macOS and Linux support in the README, including that macOS
  releases target Apple Silicon only and Linux archives are x86_64 only for
  now.
- CI now validates Windows builds and packaging alongside macOS and Linux.

### Fixed

- Atomic rename on Windows and Linux.
- EXIF orientation corrections 2, 4, 5 and 7 were applied incorrectly: the
  horizontal and vertical flips returned the untransformed image, and the two
  transpose orientations used the wrong flip axis. Photos stored with those
  orientations now display upright.
- The test suite no longer times out under the default parallel execution: the
  decode pipeline's pixel-work gate is now per-loader instead of process-wide,
  and test builds skip native Open With lookups. CI runs the macOS suite with
  the default parallelism again.

## [0.1.3] - 2026-10-17

### Added

- First Linux x86_64 release: portable archive with a no-sudo per-user
  installer, desktop launcher, and hicolor icon-theme entries.
- Dedicated, larger icon in the native macOS About panel; the Dock and Finder
  icons are unchanged.
- Screenshot of the browse view in the README.

### Changed

- Reorganized into a virtual Cargo workspace: `lumiere` (egui UI and native
  window/menu glue), `lumiere-desktop` (filesystem, workers, cache and native
  services), and `lumiere-core` (commands, session codec and portable pixels).
  Dependencies flow app → desktop → core; see [docs/structure.md](docs/structure.md).
- Improved browsing and batch trash behavior.

### Fixed

- Downsampled large images now preserve their original dimensions.
- Rust float literal warnings.

## [0.1.2] - 2026-10-13

### Added

- GPL-3.0-or-later licensing and third-party notices.

### Changed

- Replaced the Open With dialog with a preloaded application submenu.
- Refined macOS UI and viewer behavior.
- Split the application into focused modules (UI, commands, caches, tests).

### Fixed

- Rename, Move and Copy no longer overwrite existing destination files; native
  drag and drop restored.
- Hardened file operations and fixed browser context actions.

## [0.1.1] - 2026-10-11

### Fixed

- Window icon on macOS: eframe no longer overwrites the app icon with its
  default.

## [0.1.0] - 2026-10-11

### Added

- First release: three-pane image browser (folder tree, thumbnail grid,
  preview/information pane), full-screen viewer with zoom/pan/rotate/flip,
  slideshow mode, platform-adaptive UI, wide format support (HEIC/HEIF/AVIF via
  ImageIO on macOS), recoverable delete to the system Trash, and persistent
  session state.

[Unreleased]: https://github.com/fetag/lumiere/compare/v0.1.11...HEAD
[0.1.11]: https://github.com/fetag/lumiere/compare/v0.1.10...v0.1.11
[0.1.10]: https://github.com/fetag/lumiere/compare/v0.1.9...v0.1.10
[0.1.9]: https://github.com/fetag/lumiere/compare/v0.1.8...v0.1.9
[0.1.8]: https://github.com/fetag/lumiere/compare/v0.1.7...v0.1.8
[0.1.7]: https://github.com/fetag/lumiere/compare/v0.1.6...v0.1.7
[0.1.6]: https://github.com/fetag/lumiere/compare/v0.1.5...v0.1.6
[0.1.5]: https://github.com/fetag/lumiere/compare/v0.1.4...v0.1.5
[0.1.4]: https://github.com/fetag/lumiere/compare/v0.1.3...v0.1.4
[0.1.3]: https://github.com/fetag/lumiere/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/fetag/lumiere/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/fetag/lumiere/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/fetag/lumiere/releases/tag/v0.1.0
