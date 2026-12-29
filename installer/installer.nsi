; Picket installer (NSIS 3.x), per-user, no admin needed.
; Layout: Picket.exe (Rust host) + window\ (Flutter UI).
!define APP_NAME "Picket"
!define APP_VERSION "1.3.0"
!define APP_PUBLISHER "Shawn Rodis"
!define APP_URL "https://github.com/shawnrodis/Picket"

Name "${APP_NAME} ${APP_VERSION}"
; Version resource on the installer itself (patched
; 2026-12-28): an anonymous unsigned Setup exe is exactly
; what SmartScreen/Defender heuristics distrust most.
VIProductVersion "1.3.0.0"
VIAddVersionKey "ProductName" "${APP_NAME}"
VIAddVersionKey "CompanyName" "${APP_PUBLISHER}"
VIAddVersionKey "FileDescription" "Picket Setup"
VIAddVersionKey "FileVersion" "${APP_VERSION}"
VIAddVersionKey "ProductVersion" "${APP_VERSION}"
VIAddVersionKey "LegalCopyright" "Copyright (C) 2026 ${APP_PUBLISHER}"
OutFile "Picket-Setup-v${APP_VERSION}.exe"
InstallDir "$LOCALAPPDATA\Picket"
RequestExecutionLevel user
ShowInstDetails show
; Solid LZMA: materially smaller installer than the default
; zlib, same payload and install behaviour.
SetCompressor /SOLID lzma

!include "MUI2.nsh"
!define MUI_ABORTWARNING
!define MUI_ICON "..\assets\icon5.ico"
!define MUI_UNICON "..\assets\icon5.ico"
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN "$INSTDIR\Picket.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Launch Picket"
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Section "Picket" SecApp
  SectionIn RO
  SetOutPath "$INSTDIR"
  File "staging\Picket.exe"
  File "..\LICENSE"
  SetOutPath "$INSTDIR\window"
  File /r /x *.pdb /x *.lib /x *.exp "staging\window\*.*"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Picket" "DisplayName" "${APP_NAME}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Picket" "DisplayVersion" "${APP_VERSION}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Picket" "Publisher" "${APP_PUBLISHER}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Picket" "URLInfoAbout" "${APP_URL}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Picket" "UninstallString" "$\"$INSTDIR\Uninstall.exe$\""
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Picket" "DisplayIcon" "$INSTDIR\Picket.exe"
  CreateDirectory "$SMPROGRAMS\Picket"
  CreateShortcut "$SMPROGRAMS\Picket\Picket.lnk" "$INSTDIR\Picket.exe" "" "$INSTDIR\Picket.exe" 0
  CreateShortcut "$SMPROGRAMS\Picket\Uninstall.lnk" "$INSTDIR\Uninstall.exe" "" "$INSTDIR\Uninstall.exe" 0
  Exec 'ie4uinit.exe -show'
  ; Autostart is a Startup-folder shortcut, not a Run-key
  ; value (patched 2026-12-28): Run-key persistence is a
  ; classic malware marker, a visible shortcut is not. The
  ; legacy Run value is removed so upgrades migrate. The
  ; app reconciles the shortcut against its setting at
  ; startup, so creating it here only covers first boot.
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Picket"
  Delete "$SMSTARTUP\Picket.lnk"
  CreateShortcut "$SMSTARTUP\Picket.lnk" "$INSTDIR\Picket.exe" "--tray" "$INSTDIR\Picket.exe" 0
SectionEnd

Section "Uninstall"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Picket"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Picket"
  Delete "$SMPROGRAMS\Picket\Picket.lnk"
  Delete "$SMPROGRAMS\Picket\Uninstall.lnk"
  RMDir "$SMPROGRAMS\Picket"
  RMDir /r "$INSTDIR\window"
  Delete "$INSTDIR\Picket.exe"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
SectionEnd
