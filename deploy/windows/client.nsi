; The installer of the client. package.ps1 builds it and says what VERSION, FROM and TO are.
Unicode true
!include MUI2.nsh
!define KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Bunker"

Name "Bunker"
OutFile "${TO}"
; For one person, so that it needs no administrator
RequestExecutionLevel user
InstallDir "$LOCALAPPDATA\Programs\Bunker"
InstallDirRegKey HKCU "${KEY}" "InstallLocation"
SetCompressor /SOLID lzma
ManifestDPIAware true

VIProductVersion "${VERSION}.0"
VIAddVersionKey ProductName "Bunker"
VIAddVersionKey FileDescription "Bunker setup"
VIAddVersionKey FileVersion "${VERSION}"
VIAddVersionKey LegalCopyright "MIT License"

!define MUI_ICON "..\..\crates\app\icon\icon.ico"
!define MUI_UNICON "..\..\crates\app\icon\icon.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\bunker.exe"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

; Windows doesn't let anyone change a program that is running
!macro WAIT_UNTIL_CLOSED
  again:
  IfFileExists "$INSTDIR\bunker.exe" 0 closed
  ClearErrors
  FileOpen $0 "$INSTDIR\bunker.exe" a
  IfErrors 0 free
  MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "Bunker is open. Close it, then try again." /SD IDCANCEL IDRETRY again
  SetErrorLevel 1
  Abort
  free:
  FileClose $0
  closed:
!macroend

Section
  !insertmacro WAIT_UNTIL_CLOSED
  SetOutPath "$INSTDIR"
  File "${FROM}\bunker.exe"
  File "${FROM}\LICENSES.txt"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  CreateShortcut "$SMPROGRAMS\Bunker.lnk" "$INSTDIR\bunker.exe"
  WriteRegStr HKCU "${KEY}" "DisplayName" "Bunker"
  WriteRegStr HKCU "${KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${KEY}" "DisplayIcon" "$INSTDIR\bunker.exe"
  WriteRegStr HKCU "${KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${KEY}" "NoRepair" 1
  SectionGetSize 0 $0
  WriteRegDWORD HKCU "${KEY}" "EstimatedSize" $0
SectionEnd

; Settings stay, for when it is installed again
Section Uninstall
  !insertmacro WAIT_UNTIL_CLOSED
  Delete "$INSTDIR\bunker.exe"
  Delete "$INSTDIR\LICENSES.txt"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\Bunker.lnk"
  DeleteRegKey HKCU "${KEY}"
SectionEnd
