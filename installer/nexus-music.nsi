; Windows installer for Nexus Music. Per-user: no administrator prompt.
; Build with scripts/package-windows, which passes -DVERSION=x.y.z.

Unicode true
!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"
!include "StrFunc.nsh"
${Using:StrFunc} StrStr

!define APP_NAME "Nexus Music"
!define APP_EXE "NexusMusic.exe"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\NexusMusic"
; How long a running copy is given to end by itself before it is ended outright. Its own end
; is bounded at about 19 s and takes 2 to 4 s as a rule; an update starts this installer once
; that end is done, or 25 s after it began if it hangs (src/update.rs, HANDOVER_DEADLINE).
!define APP_END_WAIT_MS 30000

Name "${APP_NAME}"
OutFile "../dist/NexusMusic-Setup-${VERSION}.exe"
InstallDir "$LOCALAPPDATA\Programs\${APP_NAME}"
InstallDirRegKey HKCU "Software\${APP_NAME}" "InstallDir"
RequestExecutionLevel user
SetCompressor /SOLID lzma

VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "${APP_NAME}"
VIAddVersionKey "FileDescription" "${APP_NAME} Setup"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" ""

!define MUI_ICON "../assets/app-icon.ico"
!define MUI_UNICON "../assets/app-icon.ico"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN "$INSTDIR\${APP_EXE}"
!define MUI_FINISHPAGE_RUN_TEXT "Open ${APP_NAME}"

!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

; Pushes 1 while a copy of the app is running, else 0 (also when that can't be told).
Function AppRunning
  nsExec::ExecToStack 'tasklist /FI "IMAGENAME eq ${APP_EXE}" /NH /FO CSV'
  Pop $0
  Pop $1
  ${StrStr} $2 $1 '"${APP_EXE}"'
  ${If} $2 == ""
    Push 0
  ${Else}
    Push 1
  ${EndIf}
FunctionEnd

; Pushes 0 once no copy of the app runs, or 1 if one still does after $R8 milliseconds.
Function WaitForAppEnd
  System::Call 'kernel32::GetTickCount() i .r3'
  ${Do}
    Call AppRunning
    Pop $0
    ${If} $0 == 0
      ${ExitDo}
    ${EndIf}
    System::Call 'kernel32::GetTickCount() i .r4'
    IntOp $4 $4 - $3
    ${If} $4 >= $R8
      ${ExitDo}
    ${EndIf}
    Sleep 250
  ${Loop}
  Push $0
FunctionEnd

Section "Install"
  ; An upgrade can't replace the program while it's running. Ending it outright cuts short
  ; what its end saves and says (C57), so a running copy is given the chance to end by itself:
  ; - Quiet (/S, how the app updates itself: it starts this installer as it ends): wait up to
  ;   APP_END_WAIT_MS, then end a copy still running outright, so one that hangs is still
  ;   replaced.
  ; - From a double-click: the person is asked to quit it (Retry once done, Ignore to have it
  ;   ended outright, as before, Abort to stop). No message is sent to its windows: a close
  ;   sent to all of them reaches hidden ones the app needs for its own end.
  Call AppRunning
  Pop $0
  ${If} $0 == 1
    ${If} ${Silent}
      DetailPrint "Waiting for ${APP_NAME} to close..."
      StrCpy $R8 ${APP_END_WAIT_MS}
      Call WaitForAppEnd
      Pop $0
    ${Else}
      ${Do}
        MessageBox MB_ABORTRETRYIGNORE|MB_ICONINFORMATION "${APP_NAME} is open. Quit it from its window or its tray icon, so it can save what it is doing, then press Retry.$\n$\nIgnore closes it now instead; what is playing stops at once." IDIGNORE app_end_ignored IDRETRY app_end_retry
        Abort
        app_end_retry:
        DetailPrint "Waiting for ${APP_NAME} to close..."
        StrCpy $R8 10000
        Call WaitForAppEnd
        Pop $0
      ${LoopUntil} $0 == 0
      app_end_ignored:
    ${EndIf}
  ${EndIf}
  nsExec::Exec 'taskkill /IM "${APP_EXE}" /F'
  Sleep 400

  SetOutPath "$INSTDIR"
  File "/oname=${APP_EXE}" "../target/x86_64-pc-windows-msvc/release/nexus-music.exe"
  WriteUninstaller "$INSTDIR\Uninstall.exe"

  CreateShortcut "$SMPROGRAMS\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}"
  CreateShortcut "$DESKTOP\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}"

  WriteRegStr HKCU "Software\${APP_NAME}" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "${APP_NAME}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\${APP_EXE}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1

  ; The app links against the Visual C++ runtime. This installer is a 32-bit program, so
  ; "Sysnative" is how it sees the real 64-bit System32.
  IfFileExists "$WINDIR\Sysnative\vcruntime140.dll" 0 runtime_missing
  IfFileExists "$WINDIR\Sysnative\msvcp140.dll" runtime_ok runtime_missing
  runtime_missing:
    MessageBox MB_YESNO|MB_ICONINFORMATION "${APP_NAME} needs the Microsoft Visual C++ runtime, which isn't on this PC yet.$\n$\nDownload it from Microsoft now? Run the file it gives you, then open ${APP_NAME}." /SD IDNO IDNO runtime_ok
    ExecShell "open" "https://aka.ms/vs/17/release/vc_redist.x64.exe"
  runtime_ok:
SectionEnd

; The app updates itself by running this installer with /S /RELAUNCH: install quietly, then
; open the new version.
Function .onInstSuccess
  ${GetParameters} $R0
  ClearErrors
  ${GetOptions} $R0 "/RELAUNCH" $R1
  IfErrors no_relaunch
  Exec '"$INSTDIR\${APP_EXE}"'
  no_relaunch:
FunctionEnd

Section "Uninstall"
  nsExec::Exec 'taskkill /IM "${APP_EXE}" /F'
  Sleep 400

  Delete "$INSTDIR\${APP_EXE}"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\${APP_NAME}.lnk"
  Delete "$DESKTOP\${APP_NAME}.lnk"
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
  DeleteRegKey HKCU "Software\${APP_NAME}"
  ; Settings and the artwork cache under %APPDATA% and %LOCALAPPDATA% are left in place,
  ; and the saved password stays in Windows Credential Manager until removed there.
SectionEnd
