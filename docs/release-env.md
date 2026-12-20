# Release build environment（三台原生機器的 mpv / 建置環境）

`docs/release.md` 是「怎麼發版」的流程；本檔記錄**三台原生建置機的實際環境**
（libmpv 位置、rootfs、工作路徑）。這些是機器本地的操作細節，发版前對照此檔，
不要再憑空猜路徑。

> 更新：2026-12-02（0.1.9）。確認狀態：`[已確認]` = 本次實地查過；`[待確認]` =
> 需再核對才能直接用。

## 工作路徑慣例（重要）

- **Windows .120**：所有建置/工作目錄一律放 `C:\workspace\`（**不是**
  `C:\Users\james\`）。
- **Linux .123**：一律放 `/home/james/workspace/`（**不是** `~/Downloads`、
  `~` 根目錄）。
- **macOS**：repo 在 `~/workspace/lumiere`，bundle 從 repo 根跑。

## 來源同步（build 前）

正常流程（2026-11-10 確認，James 手動 push）：
1. 本地 commit 完 → **push 到 GitLab（origin）**（AI 不 push，James 做）。
2. **Windows .120**：`C:\workspace\lumiere` → `git pull origin main`。
3. **Linux .123**：`~/workspace/lumiere` → `git pull origin main`。
4. **macOS**：本地，已在最新（不需 pull）。
5. 三台 pull 到最新後各自 build（對照下面「各機器 libmpv」）。

`[2026-12-02 0.1.9 實測]` 若 .123 的 `git pull` 回 `Permission denied (publickey)`：該機
沒有跑 ssh-agent、且 GitLab 的 key 不在 ssh 預設 identity 清單（`id_rsa`/
`id_ed25519`…）裡。解法＝在 `~/.ssh` 找到 GitLab 用的那支 key（用 `.pub` 內容對照
GitLab 上登記的金鑰），再 `GIT_SSH_COMMAND='ssh -i <key 路徑>' git pull origin main`。
（key 檔名屬機器本地資訊，不記錄於此檔。）

## 各機器 libmpv（video feature 的硬依賴）

video feature 經 `mpv-engine` crate link libmpv；Windows、macOS 使用本地副本，Linux 0.1.7 使用系統套件。

### Windows（.120）
- `[已確認]` `MPV_LIBRARY_DIR = C:\workspace\lumiere-official-libmpv-20261101\lib`
  （含 `mpv.lib` + `libmpv-2.dll`；2026-11-01 官方 libmpv，0.1.6 那批）。
- 建置：`$env:MPV_LIBRARY_DIR="C:\workspace\lumiere-official-libmpv-20261101\lib"; .\bundle-windows.ps1`
- 舊副本（備援）：`C:\workspace\lumiere-mpv-spike-20261030\lib`。
- `[2026-12-02 0.1.9 實測]` **.120 是無 3D 的 VM**（VirtIO DOD GPU）：wgpu 實際跑在
  **WARP（D3D12 軟光柵）**，沒有 `POLYGON_MODE_LINE` feature → 模型 viewer 的
  wireframe checkbox 會靜默 fallback 成 solid（無效不報錯），任何 wgpu line
  primitive 功能都可能畫錯（0.1.9 的 floor grid 被當成填充三角形畫出白色鋸齒帶，
  已移除，commit `8cee11f`）。**3D 渲染異常先用 macOS 本機（Metal、真 GPU）同檔同
  commit 做控制組**，確認是否後端專屬再動代碼。
- `[2026-12-02 0.1.9 實測]` 遠端 build 的可靠跑法（從 mac ssh）：.120 預設 shell 是
  cmd，**單引號在 cmd 裡是字元**（`cmd /c '…'` 必壞）；`Start-Process -WindowStyle
  Hidden` 帶 ArgumentList 會因多層引號轉譯靜默不跑。可用模式＝寫小 .ps1 放
  `C:\workspace\`，本地背景 ssh 執行、log 落本地：
  `ssh james@192.168.9.120 "powershell -NoProfile -ExecutionPolicy Bypass -File C:\workspace\build.ps1" > /tmp/build.log 2>&1 &`，
  之後 ssh 查 log / `Get-Process cargo` 跟進度。

### macOS（本機）
- `[硬依賴、不可刪]` mpv dylibs（含 `libmpv.2.dylib` + 全套 mpv 相依 dylib，約 44 個 /
  102MB、x86_64+arm64）在 `dist/Lumiere-video-test.app/Contents/Frameworks/`（repo 內
  `dist/`）。**這是本機唯一的 mpv 來源**：`bundle.sh` 以 `LUMIERE_MPV_FRAMEWORKS` 把整目錄
  複製進新 app，linker 用指向它的 `dist/mpv-link/libmpv.dylib` symlink。刪除後
  `--features video` 無法建置——**清理 `dist/` 時必須保留此目錄與 `mpv-link` symlink**。
- `[還原方式]`（2026-11-13：此目錄曾隨 `dist/` 清理遺失，已從本機已安裝的
  `/Applications/Lumiere.app`（0.1.7）複製回來。）再遺失時，從任何已安裝的
  Lumiere.app 或 macOS release zip 的 `Contents/Frameworks/` 複製即可：
  ```sh
  mkdir -p dist/Lumiere-video-test.app/Contents
  cp -R <Lumiere.app>/Contents/Frameworks dist/Lumiere-video-test.app/Contents/Frameworks
  mkdir -p dist/mpv-link
  ln -sf ../Lumiere-video-test.app/Contents/Frameworks/libmpv.2.dylib dist/mpv-link/libmpv.dylib
  ```
- `[已清掉]` 0.1.6 release 產物（`lumiere-v0.1.6-macos-arm64.zip`）原在
  `dist/release-v0.1.6/`，已隨 `dist/` 清理不存在；0.1.7 建置不依賴它。
- `[已實測]` 該目錄只有 `libmpv.2.dylib`，linker 需要無版本名稱。symlink 就位後
  `./bundle.sh` 可直接執行（預設值即指向 `dist/` 的這兩處；mpv 放在別處才需要以
  `MPV_LIBRARY_DIR` / `LUMIERE_MPV_FRAMEWORKS` 覆寫）：
  ```sh
  mkdir -p dist/mpv-link
  ln -sf ../Lumiere-video-test.app/Contents/Frameworks/libmpv.2.dylib dist/mpv-link/libmpv.dylib
  ./bundle.sh
  ```
- `[2026-12-02 0.1.9 實測]` 本機跑測試（含 video feature）需要兩個 env：link 用
  `MPV_LIBRARY_DIR=dist/mpv-link`；runtime dyld 找不到 dylib 時要
  `DYLD_FALLBACK_LIBRARY_PATH=<絕對路徑>/dist/Lumiere-video-test.app/Contents/Frameworks`
  （**相対路徑無效**，dyld 是相對於 binary 解析）。0.1.9 全 103 個測試通過。
- `[2026-12-20]` `bundle.sh` 的 release 產物是 `lumiere-v<version>-macos-<arch>.dmg`
  （拖曳安裝磁碟映像，系統內建 `hdiutil` 建立，零額外依賴；staging 目錄與輸出檔分離，
  否則映像會把自己包進去）。macOS 27+ 已將 `hdiutil` 標記 deprecated（官方建議
  `diskutil image`），實測 `create`/`verify` 仍正常、僅 `attach`/`detach` 會印警告，
  不影響建置。
- `third-party/iina-1.5.0/` 只有授權檔（LICENSE/Credits/versions.env），**不是**
  Frameworks 來源，別搞錯。

### Linux（.123）
- `[0.1.7 已實測]` 直接在 Linux Mint 22.3 host 建置，使用系統 `libmpv.so.2`；
  binary 需要 GLIBC_2.39（`objdump -T`），不再宣稱支援 Ubuntu 22.04。
  ```sh
  mkdir -p ~/workspace/lumiere-mpv-link
  ln -sfn /usr/lib/x86_64-linux-gnu/libmpv.so.2 ~/workspace/lumiere-mpv-link/libmpv.so
  cd ~/workspace/lumiere
  . "$HOME/.cargo/env"
  export RUSTFLAGS="-L native=$HOME/workspace/lumiere-mpv-link"
  ./bundle-linux.sh
  ./bundle-linux-deb.sh
  ./bundle-linux-appimage.sh
  ```
  三種包裝皆已產出；GUI、影片與模型仍需使用者驗收。
- `[已確認]` 0.1.6 實際環境（實地查證）：
  - **Ubuntu base**：`ubuntu-base-22.04.5-base-amd64.tar.gz`（jammy，29MB）。
  - **libmpv**：`libmpv1` / `libmpv-dev` = **0.34.1-1ubuntu3**（soname
    `libmpv.so.1`，檔 `libmpv.so.1.109.0`）。
  - **Rust**：`1.91.1-x86_64-unknown-linux-gnu`（rustup default）。
  - **已安裝套件**：365 個（清單存 `scripts/linux-release-packages.txt`）。
  - 0.1.6 完整工作目錄：`/home/james/workspace/lumiere-release-0.1.6/`（`rootfs/`
    + `work/`：source、`mpv-spike`、`rustup`/`cargo` CARGO/RUSTUP_HOME、linuxdeploy
    AppImage、validation logs）。0.1.6 是互動式 probe 建置，無單一成文 build 腳本。
- **舊 rootfs 重建嘗試（未驗證，不可當作可重現的 release 流程）**：
  - `scripts/linux-release-rootfs.sh`：從 ubuntu-base tarball +
    `linux-release-packages.txt` 重建 rootfs（apt 裝 libmpv-dev + build 相依 +
    rustup Rust 1.91.1）。需 root。
  - `scripts/linux-release-packages.txt`：0.1.6 rootfs 的 365 套件清單（重建立參考）。
  - 套件版本未固定；腳本會刪除目標目錄，執行前須先審查，勿指向既有 rootfs。
  - rootless chroot 嘗試未成功；不能據此聲稱已驗證 0.1.6 的建置流程。

## 发版前檢查清單（對照本檔）

1. 工作路徑在 `C:\workspace\`（Win）/ `/home/james/workspace/`（Linux）下。
2. 各機 mpv 路徑存在（Windows `mpv.lib`+`libmpv-2.dll`；macOS Frameworks
   有全套 dylib、且 `dist/mpv-link/libmpv.dylib` symlink 可解析；Linux host 有
   `libmpv.so.2` 與 link symlink）。
3. 確認 Linux 產物實際 glibc 需求及 README 說明一致。
4. `bundle*.sh`/`.ps1` 都是 `--features video,models`、`--locked`。
5. `.123` 的 `git pull` 若回 `Permission denied (publickey)`，用
   `GIT_SSH_COMMAND` 帶上 GitLab key（見「來源同步」）。
6. 3D viewer 渲染異常：.120 是 WARP 軟光柵，先用 macOS 控制組排除後端問題
   （見 Windows 節）。
5. `[2026-11-13 增補]` push 前在 macOS 本機跑跨平台編譯檢查：`#[cfg(target_os =
   "windows")]` / `"linux"` 的代碼在 macOS 的 CI 三關下**完全不會被編譯**，編譯
   錯誤只有到原生 build 機才會暴露（本次 Windows 16 個、Linux 1 個 filetypes 編譯
   錯誤皆因此延遲到 .120/.123 build 才發現）。windows target 需 `llvm-rc`
   （`/opt/homebrew/opt/llvm/bin`，供 build.rs 的 resource 步驟）；兩個 target 若
   未安裝先 `rustup target add`：
   ```sh
   export PATH="/opt/homebrew/opt/llvm/bin:$PATH"
   cargo clippy --locked -p lumiere --target x86_64-pc-windows-msvc \
       --features video,models --all-targets -- -D warnings
   cargo clippy --locked -p lumiere --target x86_64-unknown-linux-gnu \
       --features video,models --all-targets -- -D warnings
   ```
