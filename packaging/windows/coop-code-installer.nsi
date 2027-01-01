Unicode True
SetCompressor /SOLID lzma
SetCompressorDictSize 64

!define COOP_APP_NAME "Co-op Code"
!define COOP_COMPANY "Co-op Code"
!define COOP_VERSION "0.2.0"
!define COOP_VI_VERSION "0.2.0.0"
!define COOP_APP_ID "io.coopcode.desktop"
!define COOP_UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${COOP_APP_ID}"
!addplugindir "${COOP_PLUGIN_DIR}"
!ifdef COOP_TEST_ID
  !define COOP_TEST_ROOT "Software\CoopCodeInstallerTest\${COOP_TEST_ID}"
  !define MACHINE_HIVE HKCU
  !define MACHINE_KEY "${COOP_TEST_ROOT}\LM64\${COOP_UNINST_KEY}"
  !define USER_HIVE HKCU
  !define USER_KEY "${COOP_TEST_ROOT}\CU64\${COOP_UNINST_KEY}"
!else
  !define MACHINE_HIVE HKLM
  !define MACHINE_KEY "${COOP_UNINST_KEY}"
  !define USER_HIVE HKU
  !define USER_KEY "$OwnerSid\${COOP_UNINST_KEY}"
!endif
!define COOP_UNINST_EXE "Uninstall-CoopCode.exe"

!ifndef STAGE_DIR
  !define STAGE_DIR "..\..\dist\staging\win-x64"
!endif
!ifndef OUT_FILE
  !define OUT_FILE "..\..\dist\release-v0.2.0\Co-op-Code-0.2.0-windows-x64-setup.exe"
!endif

!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"
!include "x64.nsh"
!include "nsDialogs.nsh"
!include "coop-installer-helpers.nsh"

!insertmacro GetParameters
!insertmacro GetOptions
!insertmacro GetParent
!insertmacro GetSize
!insertmacro un.GetParameters
!insertmacro un.GetOptions
!insertmacro un.GetParent

Name "${COOP_APP_NAME} ${COOP_VERSION}"
OutFile "${OUT_FILE}"
RequestExecutionLevel user
ShowInstDetails show
ShowUnInstDetails show

VIProductVersion "${COOP_VI_VERSION}"
VIAddVersionKey "ProductName" "${COOP_APP_NAME}"
VIAddVersionKey "CompanyName" "${COOP_COMPANY}"
VIAddVersionKey "FileDescription" "${COOP_APP_NAME} Native Desktop Installer"
VIAddVersionKey "FileVersion" "${COOP_VI_VERSION}"
VIAddVersionKey "ProductVersion" "${COOP_VERSION}"
VIAddVersionKey "LegalCopyright" "Co-op Code contributors"

!define MUI_LANGDLL_ALLLANGUAGES
!define MUI_ABORTWARNING
!define MUI_ICON "..\..\assets\prod\coop-code-windows.ico"
!define MUI_UNICON "..\..\assets\prod\coop-code-windows.ico"
!define MUI_HEADERIMAGE
!define MUI_HEADERIMAGE_BITMAP "..\..\assets\installer-header.bmp"
!define MUI_WELCOMEFINISHPAGE_BITMAP "..\..\assets\installer-sidebar.bmp"

!define MUI_PAGE_CUSTOMFUNCTION_PRE CoopSkipIfAutoStart
!insertmacro MUI_PAGE_WELCOME
Page custom CoopScopePageCreate CoopScopePageLeave
!define MUI_PAGE_CUSTOMFUNCTION_PRE CoopSkipIfAutoStart
!define MUI_PAGE_CUSTOMFUNCTION_LEAVE CoopDirLeave
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_TEXT "$(CoopStrLaunchApp)"
!define MUI_FINISHPAGE_RUN_FUNCTION "CoopLaunchAppDeElevated"
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "TradChinese"
!insertmacro MUI_LANGUAGE "German"
!insertmacro MUI_LANGUAGE "SpanishInternational"
!insertmacro MUI_LANGUAGE "French"
!insertmacro MUI_LANGUAGE "Japanese"
!insertmacro MUI_LANGUAGE "Korean"
!insertmacro MUI_LANGUAGE "PortugueseBR"
!insertmacro MUI_LANGUAGE "Russian"
!insertmacro MUI_LANGUAGE "Swedish"

Var SkipShortcuts
Var IsAdmin
Var InstallScope
Var ExplicitScope
Var HasExplicitInstDir
Var HasExplicitLang
Var AutoStartInstall
Var IsElevatedRelaunch
Var DetectedDir
Var NewHKLMDir
Var NewHKCUDir
Var LegacyHKLMDir
Var LegacyHKCUDir
Var ScopeDialog
Var ScopeRadioCurrent
Var ScopeRadioAll
Var UninstScope
Var OwnerSid
Var NeedMachineAccess
Var LinkDesktop
Var LinkPrograms

!include "coop-installer-i18n.nsh"
!insertmacro MUI_RESERVEFILE_LANGDLL

!insertmacro CoopDefinePathHelpers ""
!insertmacro CoopDefinePathHelpers "un."

Function .onInit
  ${If} ${RunningX64}
    SetRegView 64
  ${EndIf}

  UserInfo::GetAccountType
  Pop $0
  ${If} $0 == "Admin"
    StrCpy $IsAdmin "1"
  ${Else}
    StrCpy $IsAdmin "0"
  ${EndIf}

  !insertmacro CoopResolveSkipShortcuts $SkipShortcuts GetParameters GetOptions
  StrCpy $ExplicitScope ""
  StrCpy $HasExplicitLang "0"
  StrCpy $AutoStartInstall "0"
  StrCpy $IsElevatedRelaunch "0"
  StrCpy $DetectedDir ""

  ${If} $INSTDIR != ""
    StrCpy $HasExplicitInstDir "1"
    Push "$INSTDIR"
    Call CoopNormalizePath
    Pop $INSTDIR
  ${Else}
    StrCpy $HasExplicitInstDir "0"
  ${EndIf}

  ${GetParameters} $9
  ClearErrors
  ${GetOptions} $9 "/LANG=" $R2
  ${IfNot} ${Errors}
  ${AndIf} $R2 != ""
    StrCpy $LANGUAGE $R2
    StrCpy $HasExplicitLang "1"
  ${EndIf}
  ${If} $HasExplicitLang != "1"
    ClearErrors
    ${GetOptions} $9 "/COOP_LANG=" $R2
    ${IfNot} ${Errors}
    ${AndIf} $R2 != ""
      StrCpy $LANGUAGE $R2
      StrCpy $HasExplicitLang "1"
    ${EndIf}
  ${EndIf}
  ClearErrors
  ${GetOptions} $9 "/COOP_START_INSTALL=" $R2
  ${IfNot} ${Errors}
  ${AndIf} $R2 == "1"
    StrCpy $AutoStartInstall "1"
  ${EndIf}
  ClearErrors
  ${GetOptions} $9 "/COOP_ELEVATED=" $R2
  ${IfNot} ${Errors}
  ${AndIf} $R2 == "1"
    StrCpy $IsElevatedRelaunch "1"
  ${EndIf}
  ClearErrors
  ${GetOptions} $9 "/COOP_SCOPE=" $R2
  ${IfNot} ${Errors}
    ${If} $R2 == "all"
    ${OrIf} $R2 == "current"
      StrCpy $ExplicitScope $R2
    ${EndIf}
  ${EndIf}
  ClearErrors
  ${GetOptions} $9 "/ALLUSERS" $R2
  ${IfNot} ${Errors}
    StrCpy $ExplicitScope "all"
  ${EndIf}
  ClearErrors
  ${GetOptions} $9 "/CURRENTUSER" $R2
  ${IfNot} ${Errors}
    StrCpy $ExplicitScope "current"
  ${EndIf}
  ClearErrors

!ifdef COOP_TEST_ID
  StrCpy $IsAdmin "1"
!endif
  ${If} $IsElevatedRelaunch == "1"
  ${AndIf} $IsAdmin != "1"
    ${IfNot} ${Silent}
      MessageBox MB_OK|MB_ICONEXCLAMATION "$(CoopStrAdminRequired)"
    ${EndIf}
    SetErrorLevel 5
    Abort
  ${EndIf}

  ${If} $IsElevatedRelaunch == "1"
    ${GetOptions} $9 "/COOP_OWNER=" $OwnerSid
  ${EndIf}
  !insertmacro CoopDetectInstallations
  Call CoopResolveInitialTarget

  ${If} ${Silent}
  ${AndIf} $IsAdmin != "1"
    ${If} $InstallScope == "all"
    ${OrIf} $NeedMachineAccess == "1"
      Call CoopElevate
    ${EndIf}
  ${EndIf}

  ${IfNot} ${Silent}
  ${AndIf} $AutoStartInstall != "1"
  ${AndIf} $IsElevatedRelaunch != "1"
  ${AndIf} $HasExplicitLang != "1"
    !insertmacro MUI_LANGDLL_DISPLAY
  ${EndIf}
FunctionEnd

Function CoopResolveInitialTarget
  ${If} $HasExplicitInstDir == "1"
    ${If} $ExplicitScope != ""
      StrCpy $InstallScope $ExplicitScope
    ${Else}
      Push "$INSTDIR"
      Call CoopIsUnderProgramFiles
      Pop $R4
      ${If} $R4 == "1"
        StrCpy $InstallScope "all"
      ${ElseIf} $LegacyHKLMDir != ""
      ${AndIf} $INSTDIR == $LegacyHKLMDir
        StrCpy $InstallScope "all"
      ${ElseIf} $NewHKLMDir != ""
      ${AndIf} $INSTDIR == $NewHKLMDir
        StrCpy $InstallScope "all"
      ${Else}
        StrCpy $InstallScope "current"
      ${EndIf}
    ${EndIf}
    ${If} $INSTDIR == $NewHKLMDir
    ${OrIf} $INSTDIR == $NewHKCUDir
    ${OrIf} $INSTDIR == $LegacyHKLMDir
    ${OrIf} $INSTDIR == $LegacyHKCUDir
      StrCpy $DetectedDir "$INSTDIR"
    ${EndIf}
    Return
  ${EndIf}

  ${If} $ExplicitScope != ""
    StrCpy $InstallScope $ExplicitScope
  ${ElseIf} $LegacyHKCUDir != ""
    StrCpy $InstallScope "current"
  ${ElseIf} $LegacyHKLMDir != ""
    StrCpy $InstallScope "all"
  ${ElseIf} $NewHKCUDir == ""
  ${AndIf} $NewHKLMDir != ""
    StrCpy $InstallScope "all"
  ${Else}
    StrCpy $InstallScope "current"
  ${EndIf}
  Call CoopSelectScopeDirectory
FunctionEnd

Function CoopSelectScopeDirectory
  ${If} $InstallScope == "all"
    StrCpy $DetectedDir $LegacyHKLMDir
    ${If} $DetectedDir == ""
      StrCpy $DetectedDir $NewHKLMDir
    ${EndIf}
    StrCpy $INSTDIR "$PROGRAMFILES64\${COOP_APP_NAME}"
  ${Else}
    StrCpy $DetectedDir $LegacyHKCUDir
    ${If} $DetectedDir == ""
      StrCpy $DetectedDir $NewHKCUDir
    ${EndIf}
    StrCpy $INSTDIR "$LOCALAPPDATA\Programs\${COOP_APP_NAME}"
  ${EndIf}
  ${If} $DetectedDir != ""
    StrCpy $INSTDIR $DetectedDir
  ${EndIf}
FunctionEnd

Function CoopSkipIfAutoStart
  ${If} $AutoStartInstall == "1"
    Abort
  ${EndIf}
FunctionEnd

Function CoopScopePageCreate
  ${If} $AutoStartInstall == "1"
    Abort
  ${EndIf}
  !insertmacro MUI_HEADER_TEXT "$(CoopStrScopeTitle)" "$(CoopStrScopeSubtitle)"
  nsDialogs::Create 1018
  Pop $ScopeDialog
  ${If} $ScopeDialog == error
    Abort
  ${EndIf}

  ${NSD_CreateRadioButton} 0 12u 100% 18u "$(CoopStrScopeCurrent)"
  Pop $ScopeRadioCurrent
  ${NSD_CreateRadioButton} 0 36u 100% 18u "$(CoopStrScopeAll)"
  Pop $ScopeRadioAll

  ${If} $InstallScope == "all"
    ${NSD_Check} $ScopeRadioAll
  ${Else}
    ${NSD_Check} $ScopeRadioCurrent
  ${EndIf}

  ${If} $DetectedDir != ""
    ${NSD_CreateLabel} 0 66u 100% 44u "$(CoopStrLegacyFound)"
    Pop $0
  ${EndIf}
  nsDialogs::Show
FunctionEnd

Function CoopScopePageLeave
  StrCpy $1 $InstallScope
  ${NSD_GetState} $ScopeRadioAll $0
  ${If} $0 == ${BST_CHECKED}
    StrCpy $InstallScope "all"
  ${Else}
    StrCpy $InstallScope "current"
  ${EndIf}
  ${If} $HasExplicitInstDir != "1"
  ${AndIf} $InstallScope != $1
    Call CoopSelectScopeDirectory
  ${EndIf}
FunctionEnd

Function CoopDirLeave
  Push "$INSTDIR"
  Call CoopNormalizePath
  Pop $INSTDIR

  Push "$INSTDIR"
  Call CoopIsDirWritable
  Pop $R3
  Push "$INSTDIR"
  Call CoopIsUnderProgramFiles
  Pop $R4

  ${If} $R4 == "1"
  ${OrIf} $R3 != "1"
    StrCpy $InstallScope "all"
  ${ElseIf} $LegacyHKLMDir != ""
  ${AndIf} $INSTDIR == $LegacyHKLMDir
    StrCpy $InstallScope "all"
  ${ElseIf} $NewHKLMDir != ""
  ${AndIf} $INSTDIR == $NewHKLMDir
    StrCpy $InstallScope "all"
  ${EndIf}

  ${If} $InstallScope == "all"
    StrCpy $NeedMachineAccess "1"
  ${EndIf}
  ${If} $IsAdmin != "1"
  ${AndIf} $NeedMachineAccess == "1"
    Call CoopElevate
  ${EndIf}
FunctionEnd

Function CoopElevate
  StrCpy $1 '/COOP_ELEVATED=1 /COOP_START_INSTALL=1 /LANG=$LANGUAGE /COOP_SCOPE=$InstallScope /COOP_OWNER=$OwnerSid'
  ${If} ${Silent}
    StrCpy $1 '/S $1'
  ${EndIf}
  ${If} $SkipShortcuts == "1"
    StrCpy $1 '$1 /SKIP_SHORTCUTS=1'
  ${EndIf}
  ; NSIS requires the unquoted /D= argument last, including paths with spaces.
  StrCpy $1 '$1 /D=$INSTDIR'
  System::Call 'kernel32::SetEnvironmentVariableW(w "COOP_SETUP_FILE", w "$EXEPATH")'
  System::Call 'kernel32::SetEnvironmentVariableW(w "COOP_SETUP_ARGS", w r1)'
  HideWindow
  nsExec::ExecToStack '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command "try { $$child = Start-Process -FilePath $$env:COOP_SETUP_FILE -ArgumentList $$env:COOP_SETUP_ARGS -Verb RunAs -PassThru -ErrorAction Stop; $$child.WaitForExit(); exit $$child.ExitCode } catch { exit 5 }"'
  Pop $0
  Pop $1
  ${If} $0 == "error"
  ${OrIf} $0 == "timeout"
    StrCpy $0 5
  ${EndIf}
  ${If} $0 == 5
  ${AndIfNot} ${Silent}
    MessageBox MB_OK|MB_ICONEXCLAMATION "$(CoopStrAdminRequired)"
  ${EndIf}
  SetErrorLevel $0
  Quit
FunctionEnd

Function CoopLaunchAppDeElevated
  ${If} $IsAdmin == "1"
    Exec '"$WINDIR\explorer.exe" "$INSTDIR\coop-desktop.exe"'
  ${Else}
    Exec '"$INSTDIR\coop-desktop.exe"'
  ${EndIf}
FunctionEnd

Section "Co-op Code" SecMain
  SectionIn RO

  DetailPrint "$(CoopStrStopRunning)"
  !insertmacro CoopUpgrade Prepare

  ClearErrors
  SetOutPath "$INSTDIR"
  File "${STAGE_DIR}\coop-desktop.exe"
  File "${STAGE_DIR}\coop-server.exe"

  SetOutPath "$INSTDIR\resources\web"
  File /r "${STAGE_DIR}\resources\web\*.*"

!ifdef STAGE_HAS_LINUX_PAYLOAD
  SetOutPath "$INSTDIR\resources\payloads"
  File "${STAGE_DIR}\resources\payloads\coop-server-linux-x86_64-musl"
!endif

  SetOutPath "$INSTDIR"
  WriteUninstaller "$INSTDIR\${COOP_UNINST_EXE}"
  !insertmacro CoopCheckWrite

  ${If} $SkipShortcuts != "1"
    !insertmacro CoopConsolidateRegistryAndShortcuts
  ${Else}
    DetailPrint "Skipping shortcuts and registry writes (sandbox mode)."
  ${EndIf}
SectionEnd

Function un.onInit
  ${If} ${RunningX64}
    SetRegView 64
  ${EndIf}

  UserInfo::GetAccountType
  Pop $0
  ${If} $0 == "Admin"
    StrCpy $IsAdmin "1"
  ${Else}
    StrCpy $IsAdmin "0"
  ${EndIf}

  !insertmacro CoopResolveSkipShortcuts $SkipShortcuts un.GetParameters un.GetOptions
!ifdef COOP_TEST_ID
  StrCpy $IsAdmin "1"
!endif
  StrCpy $UninstScope ""
  StrCpy $IsElevatedRelaunch "0"
  StrCpy $HasExplicitLang "0"

  ${un.GetParameters} $9
  ClearErrors
  ${un.GetOptions} $9 "/allusers" $R2
  ${IfNot} ${Errors}
    StrCpy $UninstScope "all"
  ${EndIf}
  ClearErrors
  ${un.GetOptions} $9 "/currentuser" $R2
  ${IfNot} ${Errors}
    StrCpy $UninstScope "current"
  ${EndIf}
  ClearErrors
  ${un.GetOptions} $9 "/COOP_ELEVATED=" $R2
  ${IfNot} ${Errors}
  ${AndIf} $R2 == "1"
    StrCpy $IsElevatedRelaunch "1"
  ${EndIf}
  ClearErrors
  ${un.GetOptions} $9 "/LANG=" $R2
  ${IfNot} ${Errors}
  ${AndIf} $R2 != ""
    StrCpy $LANGUAGE $R2
    StrCpy $HasExplicitLang "1"
  ${EndIf}
  ${If} $HasExplicitLang != "1"
    ClearErrors
    ${un.GetOptions} $9 "/COOP_LANG=" $R2
    ${IfNot} ${Errors}
    ${AndIf} $R2 != ""
      StrCpy $LANGUAGE $R2
      StrCpy $HasExplicitLang "1"
    ${EndIf}
  ${EndIf}
  ClearErrors

  ${If} $UninstScope == ""
    Push "$INSTDIR"
    Call un.CoopNormalizePath
    Pop $R7
!ifndef COOP_SANDBOX_NO_REGISTRY
    ${If} $SkipShortcuts != "1"
      ClearErrors
      ReadRegStr $R0 ${MACHINE_HIVE} "${MACHINE_KEY}" "InstallLocation"
      ${IfNot} ${Errors}
      ${AndIf} $R0 != ""
        Push $R0
        Call un.CoopNormalizePath
        Pop $R0
        ${If} $R0 == $R7
          StrCpy $UninstScope "all"
        ${EndIf}
      ${EndIf}
    ${EndIf}
!endif
    ${If} $UninstScope == ""
      Push "$INSTDIR"
      Call un.CoopIsUnderProgramFiles
      Pop $R4
      Push "$INSTDIR"
      Call un.CoopIsDirWritable
      Pop $R3
      ${If} $R4 == "1"
      ${OrIf} $R3 != "1"
        StrCpy $UninstScope "all"
      ${Else}
        StrCpy $UninstScope "current"
      ${EndIf}
    ${EndIf}
  ${EndIf}

  ${If} $UninstScope == "all"
    SetShellVarContext all
  ${Else}
    SetShellVarContext current
  ${EndIf}

!ifndef COOP_SANDBOX_NO_REGISTRY
  ${If} $HasExplicitLang != "1"
  ${AndIf} $SkipShortcuts != "1"
    ClearErrors
    ${If} $UninstScope == "all"
      ReadRegStr $R0 ${MACHINE_HIVE} "${MACHINE_KEY}" "InstallerLanguage"
    ${Else}
!ifdef COOP_TEST_ID
      ReadRegStr $R0 HKCU "${USER_KEY}" "InstallerLanguage"
!else
      ReadRegStr $R0 HKCU "${COOP_UNINST_KEY}" "InstallerLanguage"
!endif
    ${EndIf}
    ${IfNot} ${Errors}
    ${AndIf} $R0 != ""
      StrCpy $LANGUAGE $R0
    ${EndIf}
  ${EndIf}
!endif

  ${IfNot} ${Silent}
  ${AndIf} $IsElevatedRelaunch != "1"
  ${AndIf} $HasExplicitLang != "1"
    !insertmacro MUI_LANGDLL_DISPLAY
  ${EndIf}

  ${If} $UninstScope == "all"
  ${AndIf} $IsAdmin != "1"
    ${If} ${Silent}
      SetErrorLevel 5
      Abort
    ${EndIf}
    ${If} $IsElevatedRelaunch == "1"
      MessageBox MB_OK|MB_ICONEXCLAMATION "$(CoopStrAdminRequired)"
      SetErrorLevel 5
      Abort
    ${EndIf}
    StrCpy $1 '/allusers /COOP_ELEVATED=1 /LANG=$LANGUAGE'
    ${If} $SkipShortcuts == "1"
      StrCpy $1 '$1 /SKIP_SHORTCUTS=1'
    ${EndIf}
    System::Call 'shell32::ShellExecuteW(p $HWNDPARENT, w "runas", w "$INSTDIR\${COOP_UNINST_EXE}", w r1, w "$INSTDIR", i 1) p.r2'
    IntCmpU $2 32 un_elev_denied un_elev_denied un_elev_ok
  un_elev_ok:
    Quit
  un_elev_denied:
    MessageBox MB_OK|MB_ICONEXCLAMATION "$(CoopStrAdminRequired)"
    Abort
  ${EndIf}
FunctionEnd

Section "Uninstall"
  !insertmacro CoopUpgrade Uninstall
  SetOutPath "$TEMP"
  Delete "$INSTDIR\${COOP_UNINST_EXE}"
  RMDir "$INSTDIR"
SectionEnd
