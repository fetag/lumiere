; ==============================================================
;  Lumiere - NSIS Installer Script (per-user, no admin required)
;
;  Installs Lumiere into the current user's AppData (never
;  Program Files) so setup runs without UAC elevation:
;      %LOCALAPPDATA%\Programs\Lumiere
;
;  This is the *installer* distribution. The portable .zip that
;  bundle-windows.ps1 produces is kept separately for people who
;  prefer a no-install extraction; the two do not replace each
;  other.
;
;  ------------------------------------------------------------
;  Building (run makensis from the repository root):
;
;    This installer packages the signed portable bundle that
;    bundle-windows.ps1 produces, so run that script FIRST. It
;    builds the executable, Authenticode-signs it, stages the full
;    file set into dist\lumiere-v<version>-windows-<arch>\, zips it,
;    and (since the staging directory is kept) leaves it in place
;    for this script to consume.
;
;    1. Portable bundle (also produces the .zip):
;           $env:MPV_LIBRARY_DIR="<dir with mpv.lib + libmpv-2.dll>"; .\bundle-windows.ps1
;       -> dist\lumiere-v<version>-windows-x86_64\  (signed exe + parity files)
;       -> dist\lumiere-v<version>-windows-x86_64.zip
;
;    2. Installer:
;           makensis /DAPP_VERSION=<version> lumiere_installer.nsi
;
;       APP_VERSION = the version in the root Cargo.toml
;                     [workspace.package] version (semver, e.g. 0.1.10),
;                     read the same way bundle-windows.ps1 reads it
;                     (via cargo metadata) so the staging-directory
;                     name matches. Single source of truth; do not
;                     hardcode a second copy (see docs/release.md).
;
;  Every packaged file comes from that repo-relative staging
;  directory, so - like the script itself - no machine-local path,
;  host name, or credential is committed; the version arrives as a
;  /D define on the makensis command line.
; ==============================================================

ManifestDPIAware true

;--------------------------------
; General Includes
;--------------------------------
!include "MUI2.nsh"

; CreateShortcut show-state (Win32 SW_SHOWNORMAL = 1). Guard-defined so the
; script compiles whether or not the NSIS build already provides this constant.
!ifndef SW_SHOWNORMAL
  !define SW_SHOWNORMAL 1
!endif

; File handle for the README.txt written at install time (a declared Var is
; unambiguous NSIS, independent of any numeric-register availability).
Var ReadmeFile

;--------------------------------
; Required compile-time inputs
;--------------------------------
; APP_VERSION: semver from root Cargo.toml [workspace.package] version.
!ifndef APP_VERSION
  !error "APP_VERSION not set. Pass /DAPP_VERSION=<version from Cargo.toml> (single source of truth; see docs/release.md)."
!endif

;--------------------------------
; Installer Metadata
;--------------------------------
Name                "Lumiere"
OutFile             "dist\lumiere-v${APP_VERSION}-windows-x86_64.exe"
Unicode             True

; Per-user install location (AppData\Local), NOT Program Files.
InstallDir          "$LOCALAPPDATA\Programs\Lumiere"
InstallDirRegKey    HKCU "Software\Lumiere" "InstallDir"

; User-level execution: no UAC elevation, no admin rights.
RequestExecutionLevel user

;--------------------------------
; Version Info
;--------------------------------
; VIProductVersion / FileVersion want the 4-part form NSIS expects;
; APP_VERSION is 3-part semver, so append ".0". ProductVersion and
; the registry DisplayVersion keep the raw semver.
VIProductVersion    "${APP_VERSION}.0"
VIAddVersionKey     "ProductName"      "Lumiere"
VIAddVersionKey     "ProductVersion"   "${APP_VERSION}"
VIAddVersionKey     "FileVersion"      "${APP_VERSION}.0"
VIAddVersionKey     "FileDescription"  "Lumiere Installer"
VIAddVersionKey     "LegalCopyright"   "Lumiere is GPL-3.0-or-later; see the bundled LICENSE."
VIAddVersionKey     "CompanyName"      "fetag"

;--------------------------------
; MUI Interface Settings
;--------------------------------
!define MUI_ABORTWARNING
!define MUI_ICON                          "assets\lumiere.ico"
Icon                                      "assets\lumiere.ico"
!define MUI_UNICON                        "${NSISDIR}\Contrib\Graphics\Icons\modern-uninstall.ico"
!define MUI_WELCOMEPAGE_TITLE             "Welcome to the Lumiere Setup"
!define MUI_WELCOMEPAGE_TEXT              "This wizard will install Lumiere, a classic 3.x style image browser / viewer, into your user AppData folder.$\r$\n$\r$\nNo administrator rights are required.$\r$\n$\r$\nClick Next to continue."
!define MUI_FINISHPAGE_RUN                "$INSTDIR\lumiere.exe"
!define MUI_FINISHPAGE_RUN_TEXT           "Launch Lumiere now"
!define MUI_FINISHPAGE_LINK               "Lumiere on GitHub"
!define MUI_FINISHPAGE_LINK_LOCATION      "https://github.com/fetag/lumiere"

;--------------------------------
; Pages
;--------------------------------
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "LICENSE"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

;--------------------------------
; Languages
;--------------------------------
!insertmacro MUI_LANGUAGE "English"

;--------------------------------
; Installer Section
;--------------------------------
Section "Lumiere (required)" SecMain
    SectionIn RO   ; cannot be deselected

    SetOutPath "$INSTDIR"

    ; --- Package the signed portable bundle that bundle-windows.ps1
    ;     staged into dist\lumiere-v<ver>-windows-x86_64\ ---
    ; That directory holds the Authenticode-signed lumiere.exe plus the
    ; full parity set (AppIcon.png, libmpv-2.dll, LICENSE,
    ; THIRD_PARTY_NOTICES.md, mpv-windows\, README.txt), so the
    ; installer ships exactly what the portable .zip ships, with the
    ; signed executable. Run bundle-windows.ps1 first; it leaves the
    ; staging directory in place for this script to consume.
    File /r "dist\lumiere-v${APP_VERSION}-windows-x86_64\*.*"

    ; --- Overwrite the staged README.txt (which says "no installation
    ;     is required") with installer-context text ---
    FileOpen $ReadmeFile "$INSTDIR\README.txt" w
    FileWrite $ReadmeFile "Lumiere for Windows$\r$\n"
    FileWrite $ReadmeFile "====================$\r$\n"
    FileWrite $ReadmeFile "$\r$\n"
    FileWrite $ReadmeFile "Installed to: $INSTDIR$\r$\n"
    FileWrite $ReadmeFile "$\r$\n"
    FileWrite $ReadmeFile "Launch Lumiere from the Start menu or desktop shortcut.$\r$\n"
    FileWrite $ReadmeFile "To browse a specific folder, run lumiere.exe with that folder$\r$\n"
    FileWrite $ReadmeFile "as its command-line argument.$\r$\n"
    FileWrite $ReadmeFile "$\r$\n"
    FileWrite $ReadmeFile "Your settings and session state are stored separately, under your$\r$\n"
    FileWrite $ReadmeFile "Windows user profile, and are not removed by uninstalling.$\r$\n"
    FileClose $ReadmeFile

    ; --- desktop + Start-menu shortcuts (per-user; icon from the
    ;     installed exe, which carries the compiled-in icon) ---
    CreateShortcut "$DESKTOP\Lumiere.lnk" "$INSTDIR\lumiere.exe" "" "$INSTDIR\lumiere.exe" 0 SW_SHOWNORMAL "" "Open Lumiere"
    CreateDirectory "$SMPROGRAMS\Lumiere"
    CreateShortcut "$SMPROGRAMS\Lumiere\Lumiere.lnk" "$INSTDIR\lumiere.exe" "" "$INSTDIR\lumiere.exe" 0 SW_SHOWNORMAL "" "Open Lumiere"
    CreateShortcut "$SMPROGRAMS\Lumiere\Uninstall Lumiere.lnk" "$INSTDIR\Uninstall-Lumiere.exe"

    ; --- registry (HKCU only: per-user, no admin, no HKLM writes) ---
    WriteRegStr HKCU "Software\Lumiere" "InstallDir" "$INSTDIR"
    WriteRegStr HKCU "Software\Lumiere" "Version" "${APP_VERSION}"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Lumiere" "DisplayName" "Lumiere"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Lumiere" "DisplayVersion" "${APP_VERSION}"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Lumiere" "UninstallString" '"$INSTDIR\Uninstall-Lumiere.exe"'
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Lumiere" "DisplayIcon" "$INSTDIR\lumiere.exe"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Lumiere" "Publisher" "fetag"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Lumiere" "URL:InfoAbout" "https://github.com/fetag/lumiere"
    WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Lumiere" "NoModify" 1
    WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Lumiere" "NoRepair" 1

    ; --- uninstaller ---
    WriteUninstaller "$INSTDIR\Uninstall-Lumiere.exe"
SectionEnd

;--------------------------------
; Uninstaller Section
;--------------------------------
Section "Uninstall"
    ; Shortcuts
    Delete "$DESKTOP\Lumiere.lnk"
    Delete "$SMPROGRAMS\Lumiere\Lumiere.lnk"
    Delete "$SMPROGRAMS\Lumiere\Uninstall Lumiere.lnk"
    RMDir  "$SMPROGRAMS\Lumiere"

    ; Installed files (user settings in %APPDATA%\Lumiere are left
    ; intact - they live outside $INSTDIR)
    Delete "$INSTDIR\lumiere.exe"
    Delete "$INSTDIR\AppIcon.png"
    Delete "$INSTDIR\libmpv-2.dll"
    Delete "$INSTDIR\LICENSE"
    Delete "$INSTDIR\THIRD_PARTY_NOTICES.md"
    Delete "$INSTDIR\README.txt"
    Delete "$INSTDIR\Uninstall-Lumiere.exe"
    RMDir  /r "$INSTDIR\mpv-windows"

    ; Remove the install dir only if it is now empty
    RMDir "$INSTDIR"

    ; Registry (HKCU only)
    DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Lumiere"
    DeleteRegKey HKCU "Software\Lumiere"
SectionEnd