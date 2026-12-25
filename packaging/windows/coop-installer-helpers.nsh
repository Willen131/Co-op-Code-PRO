!ifndef COOP_INSTALLER_HELPERS_NSH
!define COOP_INSTALLER_HELPERS_NSH

!macro CoopResolveSkipShortcuts OUT_VAR GET_PARAMS GET_OPTIONS
  StrCpy ${OUT_VAR} "0"
!ifdef COOP_SANDBOX_NO_REGISTRY
  StrCpy ${OUT_VAR} "1"
!endif
  ReadEnvStr $R0 "COOP_INSTALLER_SKIP_SHORTCUTS"
  StrCmp $R0 "1" 0 +2
    StrCpy ${OUT_VAR} "1"
  ClearErrors
  ${${GET_PARAMS}} $R1
  ${${GET_OPTIONS}} $R1 "/SKIP_SHORTCUTS" $R2
  ${IfNot} ${Errors}
    ${If} $R2 != "=0"
      StrCpy ${OUT_VAR} "1"
    ${EndIf}
  ${EndIf}
  ClearErrors
!macroend

!macro CoopDefinePathHelpers UNPREFIX
  Function ${UNPREFIX}CoopNormalizePath
    Exch $R0
    Push $R1
    ${Do}
      StrCpy $R1 $R0 1
      ${If} $R1 != '"'
      ${AndIf} $R1 != " "
        ${ExitDo}
      ${EndIf}
      StrCpy $R0 $R0 "" 1
    ${Loop}
    ${Do}
      StrLen $R1 $R0
      ${If} $R1 <= 3
        ${ExitDo}
      ${EndIf}
      StrCpy $R1 $R0 1 -1
      ${If} $R1 != '"'
      ${AndIf} $R1 != " "
      ${AndIf} $R1 != "\"
        ${ExitDo}
      ${EndIf}
      StrCpy $R0 $R0 -1
    ${Loop}
    Pop $R1
    Exch $R0
  FunctionEnd

  Function ${UNPREFIX}CoopIsDirWritable
    Exch $R0
    Push $R1
    Push $R2
    StrCpy $R1 $R0
    StrCpy $R0 "0"
    ${DoWhile} $R1 != ""
      ${If} ${FileExists} "$R1\*.*"
        ; FILE_ADD_FILE on the directory avoids creating a probe in a protected tree.
        System::Call 'kernel32::CreateFileW(w R1, i 2, i 7, p 0, i 3, i 0x02000000, p 0) p.R2'
        ${If} $R2 != -1
          System::Call 'kernel32::CloseHandle(p R2)'
          StrCpy $R0 "1"
        ${EndIf}
        ${ExitDo}
      ${EndIf}
      ${${UNPREFIX}GetParent} "$R1" "$R2"
      ${If} $R1 == $R2
        ${ExitDo}
      ${EndIf}
      StrCpy $R1 $R2
    ${Loop}
    Pop $R2
    Pop $R1
    Exch $R0
  FunctionEnd

  Function ${UNPREFIX}CoopIsUnderProgramFiles
    Exch $R0
    Push $R1
    Push $R2
    StrCpy $R1 "$R0\"
    StrCpy $R0 "0"
    StrLen $R2 "$PROGRAMFILES64\"
    StrCpy $R2 $R1 $R2
    StrCmp $R2 "$PROGRAMFILES64\" 0 +2
      StrCpy $R0 "1"
    StrLen $R2 "$PROGRAMFILES32\"
    StrCpy $R2 $R1 $R2
    StrCmp $R2 "$PROGRAMFILES32\" 0 +2
      StrCpy $R0 "1"
    Pop $R2
    Pop $R1
    Exch $R0
  FunctionEnd
!macroend

!macro CoopCheckWrite
  ${If} ${Errors}
    SetErrorLevel 5
    Abort
  ${EndIf}
!macroend

!macro CoopUpgrade ACTION
  InitPluginsDir
  SetOutPath "$PLUGINSDIR"
  File /oname=upgrade.ps1 "${__FILEDIR__}\upgrade.ps1"
  ; PowerShell's compiler resolves System.dll relative to its working directory first.
  SetOutPath "$SYSDIR"
  StrCpy $R9 "$WINDIR\sysnative\WindowsPowerShell\v1.0\powershell.exe"
  IfFileExists "$R9" +2 0
    StrCpy $R9 "$SYSDIR\WindowsPowerShell\v1.0\powershell.exe"
  StrCpy $R8 ""
!ifdef COOP_TEST_ID
  StrCpy $R8 "-TestId ${COOP_TEST_ID}"
!endif
  ${If} $SkipShortcuts == "1"
    StrCpy $R8 "$R8 -Offline"
  ${EndIf}
  StrCpy $R7 $InstallScope
!if "${ACTION}" == "Uninstall"
  StrCpy $R7 $UninstScope
!endif
  ; Values from the UI and the relaunch never become PowerShell source or switches.
  System::Call 'kernel32::SetEnvironmentVariableW(w "COOP_TARGET", w "$INSTDIR")'
  System::Call 'kernel32::SetEnvironmentVariableW(w "COOP_OWNER", w "$OwnerSid")'
  System::Call 'kernel32::SetEnvironmentVariableW(w "COOP_SCOPE", w R7)'
  coop_retry_${ACTION}:
  nsExec::ExecToStack '"$R9" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$PLUGINSDIR\upgrade.ps1" ${ACTION} $R8'
  Pop $R0
  Pop $R1
  DetailPrint "${ACTION}: $R0 $R1"
!ifdef COOP_TEST_ID
  FileOpen $R2 "$EXEDIR\upgrade.log" a
  FileSeek $R2 0 END
  FileWriteUTF16LE $R2 "${ACTION}: $R0 $R1 $INSTDIR$\r$\n"
  FileClose $R2
!endif
  ${If} $R0 == "3"
    ${IfNot} ${Silent}
      MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "$(CoopStrStopFailed)$\r$\n$R1" IDRETRY coop_retry_${ACTION}
    ${EndIf}
    SetErrorLevel 3
    Abort
  ${ElseIf} $R0 != "0"
    ${IfNot} ${Silent}
      MessageBox MB_OK|MB_ICONSTOP "$R1"
    ${EndIf}
    SetErrorLevel 2
    Abort
  ${EndIf}
  ClearErrors
!macroend

!macro CoopDetectInstallations
  StrCpy $NeedMachineAccess 0
  ${If} $SkipShortcuts != "1"
    !insertmacro CoopUpgrade Probe
    ReadINIStr $OwnerSid "$PLUGINSDIR\paths.ini" paths Sid
    !insertmacro CoopCheckWrite
    ReadINIStr $NeedMachineAccess "$PLUGINSDIR\paths.ini" paths Machine
    ReadINIStr $LegacyHKLMDir "$PLUGINSDIR\paths.ini" paths LegacyLM
    ReadINIStr $LegacyHKCUDir "$PLUGINSDIR\paths.ini" paths LegacyCU
    ReadINIStr $NewHKLMDir "$PLUGINSDIR\paths.ini" paths NativeLM
    ReadINIStr $NewHKCUDir "$PLUGINSDIR\paths.ini" paths NativeCU
    ClearErrors
  ${EndIf}
!macroend

!macro CoopWriteRegistration HIVE KEY PARAMS
  ClearErrors
  WriteRegStr ${HIVE} "${KEY}" "DisplayName" "${COOP_APP_NAME}"
  WriteRegStr ${HIVE} "${KEY}" "DisplayVersion" "${COOP_VERSION}"
  WriteRegStr ${HIVE} "${KEY}" "Publisher" "${COOP_COMPANY}"
  WriteRegStr ${HIVE} "${KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr ${HIVE} "${KEY}" "InstallMode" "$InstallScope"
  WriteRegStr ${HIVE} "${KEY}" "InstallerLanguage" "$LANGUAGE"
  WriteRegStr ${HIVE} "${KEY}" "DisplayIcon" '"$INSTDIR\coop-desktop.exe",0'
  WriteRegStr ${HIVE} "${KEY}" "UninstallString" '"$INSTDIR\${COOP_UNINST_EXE}"${PARAMS}'
  WriteRegStr ${HIVE} "${KEY}" "QuietUninstallString" '"$INSTDIR\${COOP_UNINST_EXE}"${PARAMS} /S'
  WriteRegDWORD ${HIVE} "${KEY}" "NoModify" 1
  WriteRegDWORD ${HIVE} "${KEY}" "NoRepair" 1
  WriteRegDWORD ${HIVE} "${KEY}" "EstimatedSize" "$0"
  !insertmacro CoopCheckWrite
!macroend

!macro CoopLink DIR
  CreateDirectory "${DIR}"
  CreateShortcut "${DIR}\${COOP_APP_NAME}.lnk" "$INSTDIR\coop-desktop.exe" "" "$INSTDIR\coop-desktop.exe" 0
  !insertmacro CoopCheckWrite
  WinShell::SetLnkAUMI "${DIR}\${COOP_APP_NAME}.lnk" "${COOP_APP_ID}"
  !insertmacro CoopCheckWrite
!macroend

!macro CoopConsolidateRegistryAndShortcuts
  DetailPrint "$(CoopStrConsolidatingReg)"
  ; The helper enumerates both RegistryView values explicitly. HKCU\Software is shared.
  SetRegView 64
  ReadINIStr $LinkDesktop "$PLUGINSDIR\paths.ini" paths Desktop
  ReadINIStr $LinkPrograms "$PLUGINSDIR\paths.ini" paths Programs
  !insertmacro CoopCheckWrite
  SetOutPath "$INSTDIR"
  !insertmacro CoopLink $LinkDesktop
  !insertmacro CoopLink $LinkPrograms
  ${GetSize} "$INSTDIR\resources\web" "/S=0K" $0 $1 $2
  FileOpen $1 "$INSTDIR\coop-desktop.exe" r
  FileSeek $1 0 END $2
  FileClose $1
  IntOp $2 $2 / 1024
  IntOp $0 $0 + $2
  FileOpen $1 "$INSTDIR\coop-server.exe" r
  FileSeek $1 0 END $2
  FileClose $1
  IntOp $2 $2 / 1024
  IntOp $0 $0 + $2
  ${If} $InstallScope == "all"
    !insertmacro CoopWriteRegistration ${MACHINE_HIVE} "${MACHINE_KEY}" " /allusers"
  ${Else}
    !insertmacro CoopWriteRegistration ${USER_HIVE} "${USER_KEY}" " /currentuser"
  ${EndIf}
  !insertmacro CoopUpgrade Commit
!macroend

!endif
