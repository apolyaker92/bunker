; The installer of the client. package.ps1 builds it and says what VERSION, FROM and TO are.
Unicode true
!include MUI2.nsh
!include FileFunc.nsh
!include LogicLib.nsh
!define KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Bunker"

; "1" when the client itself started this. Then it is about to close, and wants to be opened again.
Var Update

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
  ${If} $Update > 0
  ${AndIf} $Update < 120
    IntOp $Update $Update + 1
    Sleep 250
    Goto again
  ${EndIf}
  MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "Bunker is open. Close it, then try again." /SD IDCANCEL IDRETRY again
  SetErrorLevel 1
  Abort
  free:
  FileClose $0
  closed:
!macroend

Function .onInit
  StrCpy $Update 0
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/UPDATE" $1
  ${IfNot} ${Errors}
    StrCpy $Update 1
  ${EndIf}
FunctionEnd

Function .onInstFailed
  Delete "$INSTDIR\bunker.new"
  Call OpenAgain
FunctionEnd

Function .onInstSuccess
  Call OpenAgain
FunctionEnd

Function OpenAgain
  ${If} $Update > 0
    Exec '"$INSTDIR\bunker.exe"'
  ${EndIf}
FunctionEnd

Section
  !insertmacro WAIT_UNTIL_CLOSED
  SetOutPath "$INSTDIR"
  ; If this fails, the old one still works
  File "/oname=bunker.new" "${FROM}\bunker.exe"
  Delete "$INSTDIR\bunker.exe"
  Rename "$INSTDIR\bunker.new" "$INSTDIR\bunker.exe"
  File "${FROM}\LICENSES.txt"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  ${If} $Update = 0
    CreateShortcut "$SMPROGRAMS\Bunker.lnk" "$INSTDIR\bunker.exe"
  ${EndIf}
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
