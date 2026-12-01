# lumiere-bin (AUR)

Installs Lumiere on Arch-based systems (Arch, Omarchy, …) from the official
prebuilt GitHub release. Users install with any AUR helper:

```sh
yay -S lumiere-bin        # or: paru -S lumiere-bin
```

On Omarchy the same package is reachable through `omarchy pkg add` / the
Install menu, because that helper wraps pacman + AUR.

This directory is the source of truth for the AUR package. The AUR copy
lives at https://aur.archlinux.org/packages/lumiere-bin and is maintained
through the GitHub fork at `github.com/<maintainer>/lumiere-bin` (forked
from `github.com/aur-packages/lumiere-bin`).

## First-time submission

1. Create an AUR account (https://aur.archlinux.org/accounts/new) and add a
   PGP public key to the account profile; the git commits and the built
   package must be signed with a key the AUR knows.
2. On GitHub, fork `aur-packages/lumiere-bin` (the org creates the fork on
   demand when you submit a new package).
3. Copy `PKGBUILD` and `lumiere.install` from here into the fork and push a
   **signed** commit to `master`:

   ```sh
   git clone git@github.com:<maintainer>/lumiere-bin
   cd lumiere-bin
   # copy PKGBUILD + lumiere.install from packaging/aur/lumiere-bin/
   git add PKGBUILD lumiere.install
   git commit -S -m "lumiere-bin: initial PKGBUILD for v0.1.8"
   git push origin master
   ```

4. On an Arch machine with an AUR helper, build once; this uploads the
   signed package to the AUR:

   ```sh
   yay -S lumiere-bin
   ```

## Updating after each release

In the AUR fork (or re-sync from this directory):

1. Bump `pkgver` to the release version.
2. Take the sha256 of `lumiere-v<version>-linux-x86_64.tar.gz` from the
   release's `SHA256SUMS.txt` and put it in `sha256sums`.
3. Push a signed commit, then rebuild (`yay -Syu lumiere-bin` or
   `makepkg -si`) so the signed package on the AUR tracks the new release.

## Verification checklist

- The installed layout must match the `.deb`: app under `/opt/lumiere`,
  `/usr/bin/lumiere` symlink, `/usr/share/applications/lumiere.desktop`,
  hicolor icons.
- `lumiere --help` (or launching with a folder) works from the terminal.
- The app menu shows Lumiere with the correct icon on Wayland.
- `paccache -u lumiere-bin` / `pactree lumiere-bin` show the expected
  dependency set.
