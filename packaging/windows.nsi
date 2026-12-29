Unicode true
!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "Sections.nsh"
!include "x64.nsh"
!include "WinVer.nsh"
!define UNINSTALL "Software\Microsoft\Windows\CurrentVersion\Uninstall\Hayatty"
!define POWERSHELL '"$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -WindowStyle Hidden'
Name "Hayatty"
OutFile "..\dist\hayatty-windows-x64-setup.exe"
InstallDir "$LOCALAPPDATA\Programs\Hayatty"
RequestExecutionLevel user
AllowSkipFiles off
SetCompressor /SOLID lzma
!define MUI_ICON "..\assets\icons\app.ico"
!define MUI_UNICON "..\assets\icons\app.ico"
!define MUI_COMPONENTSPAGE_NODESC
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "Japanese"

LangString DesktopLabel ${LANG_ENGLISH} "Create a desktop shortcut"
LangString DesktopLabel ${LANG_JAPANESE} "デスクトップにショートカットを作成"
LangString FolderLabel ${LANG_ENGLISH} 'Add "Open with Hayatty" to Explorer'
LangString FolderLabel ${LANG_JAPANESE} "右クリックに「Hayatty で開く」を追加"
LangString LegacyMenu ${LANG_ENGLISH} "Open with Hayatty is available under Show more options. To retry the Windows 11 setup, toggle the option in Hayatty settings."
LangString LegacyMenu ${LANG_JAPANESE} "「Hayatty で開く」は「その他のオプションを確認」から使えます。最初のメニューへの登録は Hayatty の設定で再度オンにすると試せます。"

LangString HayattyInUse ${LANG_ENGLISH} "Cannot replace or remove hayatty.exe. Close Hayatty and any apps connected to its MCP relay, then retry."
LangString HayattyInUse ${LANG_JAPANESE} "hayatty.exe を更新または削除できません。Hayatty と MCP で接続しているアプリを終了してから、再試行してください。"

!macro RequireIdleHayatty
checkExecutable:
  ; GENERIC_WRITE, no sharing, OPEN_EXISTING. Do not create or truncate the executable.
  System::Call 'kernel32::CreateFileW(w "$INSTDIR\hayatty.exe", i 0x40000000, i 0, p 0, i 3, i 0, p 0) p.r0'
  IntPtrCmp $0 -1 executableBusy
  System::Call 'kernel32::CloseHandle(p r0)'
  Goto executableReady
executableBusy:
  MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "$(HayattyInUse)" /SD IDCANCEL IDRETRY checkExecutable
  Abort "$(HayattyInUse)"
executableReady:
!macroend

Section "Hayatty" App
  SectionIn RO
  SetShellVarContext current
  ReadRegStr $0 HKCU "${UNINSTALL}" "InstallLocation"
  StrCmp $0 "$INSTDIR" ready
  StrCmp $0 "" 0 conflict
  IfFileExists "$INSTDIR\hayatty.exe" conflict
  IfFileExists "$INSTDIR\uninstall.exe" conflict
  IfFileExists "$INSTDIR\THIRD-PARTY-NOTICES.txt" conflict
  IfFileExists "$INSTDIR\ConPTY\*.*" conflict
  IfFileExists "$SMPROGRAMS\Hayatty.lnk" conflict ready
conflict:
  Abort "Another installation or Start menu entry already exists."
ready:
  ${If} ${FileExists} "$INSTDIR\hayatty.exe"
    !insertmacro RequireIdleHayatty
  ${EndIf}
  ClearErrors
  SetOutPath "$INSTDIR"
  IfErrors 0 +2
  Abort "Could not create the Hayatty installation directory."
  ; A retry must recognize files left behind even before the uninstall entry is visible.
  WriteRegStr HKCU "${UNINSTALL}" "InstallLocation" "$INSTDIR"
  IfErrors 0 +2
  Abort "Could not record the Hayatty installation directory."
  File "/oname=hayatty.exe" "${BINARY}"
  File "${EXPLORER_DIR}\Hayatty.Explorer.dll"
  File "${EXPLORER_DIR}\Hayatty.Explorer.msix"
  File "/oname=Hayatty.Explorer.ps1" "explorer\register.ps1"
  File "..\LICENSE"
  File "..\THIRD-PARTY-NOTICES.txt"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  SetOutPath "$INSTDIR\ConPTY"
  IfErrors 0 +2
  Abort "Could not prepare the Hayatty installation files."
  File "${CONPTY_DIR}\conpty.dll"
  File "${CONPTY_DIR}\OpenConsole.exe"
  File "${CONPTY_DIR}\LICENSE.txt"
  IfErrors 0 +2
  Abort "Could not install the Hayatty ConPTY files."
  SetOutPath "$PROFILE"
  ClearErrors
  CreateShortcut "$SMPROGRAMS\Hayatty.lnk" "$INSTDIR\hayatty.exe"
  IfErrors 0 +2
  Abort "Could not create the Hayatty Start menu shortcut."
  WriteRegStr HKCU "${UNINSTALL}" "DisplayName" "Hayatty"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayIcon" "$INSTDIR\hayatty.exe"
  WriteRegStr HKCU "${UNINSTALL}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegDWORD HKCU "${UNINSTALL}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL}" "NoRepair" 1
SectionEnd

Section "$(DesktopLabel)" Desktop
  SetShellVarContext current
  SetOutPath "$PROFILE"
  ClearErrors
  CreateShortcut "$DESKTOP\Hayatty.lnk" "$INSTDIR\hayatty.exe"
  IfErrors 0 +2
  Abort "Could not create the Hayatty desktop shortcut."
  WriteRegDWORD HKCU "${UNINSTALL}" "DesktopShortcut" 1
SectionEnd

Section "$(FolderLabel)" FolderMenu
SectionEnd

Section -SaveOptions
  ${If} ${SectionIsSelected} ${FolderMenu}
    StrCpy $1 "on"
  ${Else}
    StrCpy $1 "off"
  ${EndIf}
  ClearErrors
  ExecWait '"$INSTDIR\hayatty.exe" --folder-menu $1' $0
  IfErrors menuFailed
  StrCmp $0 "0" menuSaved
menuFailed:
  Abort "Cannot update the Hayatty folder menu. Check for another installation."
menuSaved:
  WriteRegDWORD HKCU "${UNINSTALL}" "FolderMenuConfigured" 1
  ${If} ${SectionIsSelected} ${FolderMenu}
    StrCpy $3 "-Interactive"
    ${If} ${Silent}
      StrCpy $3 ""
      ${GetParameters} $1
      ${GetOptions} $1 "/LOCALMENU=" $2
      ${If} $2 == "1"
        StrCpy $3 "-Interactive"
      ${EndIf}
    ${EndIf}
    ClearErrors
    ; Windows 11 blocks script files by default. This applies to the new process only.
    ExecWait '${POWERSHELL} -ExecutionPolicy Bypass -File "$INSTDIR\Hayatty.Explorer.ps1" $3' $0
    ${If} ${Errors}
    ${OrIf} $0 != 0
      MessageBox MB_OK|MB_ICONINFORMATION "$(LegacyMenu)" /SD IDOK
    ${EndIf}
  ${EndIf}
  ${IfNot} ${SectionIsSelected} ${Desktop}
    ReadRegDWORD $0 HKCU "${UNINSTALL}" "DesktopShortcut"
    StrCmp $0 1 0 +2
    Delete "$DESKTOP\Hayatty.lnk"
    WriteRegDWORD HKCU "${UNINSTALL}" "DesktopShortcut" 0
  ${EndIf}
SectionEnd

Function .onInit
  SetShellVarContext current
  ; Default on for the first install with this option. On updates, respect changes made in Settings.
  ${GetParameters} $1
  ${GetOptions} $1 "/EXPLORER=" $2
  ${If} $2 == "0"
    !insertmacro UnselectSection ${FolderMenu}
  ${ElseIf} $2 != "1"
    ReadRegDWORD $0 HKCU "${UNINSTALL}" "FolderMenuConfigured"
    ${If} $0 == 1
      ReadRegStr $0 HKCU "Software\Classes\Directory\shell\Hayatty.OpenHere\command" ""
      ${If} $0 == ""
        !insertmacro UnselectSection ${FolderMenu}
      ${EndIf}
    ${EndIf}
  ${EndIf}
  ReadRegDWORD $0 HKCU "${UNINSTALL}" "DesktopShortcut"
  ; A shortcut we did not create must not be replaced or removed.
  ${If} ${FileExists} "$DESKTOP\Hayatty.lnk"
  ${AndIf} $0 != 1
    SectionSetFlags ${Desktop} ${SF_RO}
    Return
  ${EndIf}
  ${GetParameters} $1
  ${GetOptions} $1 "/DESKTOP=" $2
  ${If} $2 == "0"
    !insertmacro UnselectSection ${Desktop}
  ${ElseIf} $2 != "1"
  ${AndIf} $0 == "0"
    !insertmacro UnselectSection ${Desktop}
  ${EndIf}
FunctionEnd

Section "Uninstall"
  SetShellVarContext current
  !insertmacro RequireIdleHayatty
  ${If} ${AtLeastBuild} 22000
    ClearErrors
    ; Group Policy can block script files whatever the arguments say. Removal must not depend on one.
    ExecWait `${POWERSHELL} -Command "$$ErrorActionPreference = 'Stop'; Get-AppxPackage -Name owayo.Hayatty.Explorer | Remove-AppxPackage"` $0
    IfErrors failed
    StrCmp $0 "0" 0 failed
  ${EndIf}
  ClearErrors
  ExecWait '"$INSTDIR\hayatty.exe" --folder-menu off' $0
  IfErrors failed
  StrCmp $0 "0" +2
  Goto failed
  ExecWait '"$INSTDIR\hayatty.exe" --remove-batch-handler' $0
  IfErrors failed
  StrCmp $0 "0" remove
failed:
  Abort "Failed to restore Explorer settings."
remove:
  Delete "$INSTDIR\hayatty.exe"
  IfFileExists "$INSTDIR\hayatty.exe" 0 removed
  Abort "Please quit Hayatty before uninstalling."
removed:
  Delete "$SMPROGRAMS\Hayatty.lnk"
  ReadRegDWORD $0 HKCU "${UNINSTALL}" "DesktopShortcut"
  StrCmp $0 1 0 +2
  Delete "$DESKTOP\Hayatty.lnk"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\THIRD-PARTY-NOTICES.txt"
  Delete "$INSTDIR\ConPTY\conpty.dll"
  Delete "$INSTDIR\ConPTY\OpenConsole.exe"
  Delete "$INSTDIR\ConPTY\LICENSE.txt"
  RMDir "$INSTDIR\ConPTY"
  Delete "$INSTDIR\Hayatty.Explorer.dll"
  Delete "$INSTDIR\Hayatty.Explorer.msix"
  Delete "$INSTDIR\Hayatty.Explorer.ps1"
  Delete "$INSTDIR\uninstall.exe"
  DeleteRegKey HKCU "${UNINSTALL}"
  RMDir "$INSTDIR"
SectionEnd
