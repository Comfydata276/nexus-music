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
; How long a running copy is given to end by itself before it is ended outright. An update
; starts this installer at the press, while the app is still whole, and the app's end follows
; at once. That end is bounded at about 26 s (Controller::quit and src/main.rs: the queue's
; writer 5 s before the leave, the leave 2 s, the queue's writer again 5 s, the listening
; journal 5 s, diagnostics 5 s, the Nexus server's component up to 4 s — 2 s for any helper
; start in flight and 2 s to reap, besides a few small file writes) and takes well under a
; second to 4 s as a rule.
!define APP_END_WAIT_MS 30000
; The longest any one helper (tasklist, taskkill) is waited for. One that takes longer is ended
; and counts as "can't be told", so no path leaves a quiet installer waiting for ever.
!define HELPER_WAIT_MS 5000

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

; Pushes 1 while a copy of the app is running, else 0 (also when that can't be told: tasklist
; missing, failing, or not done within HELPER_WAIT_MS).
Function AppRunning
  StrCpy $1 ""
  nsExec::ExecToStack /TIMEOUT=${HELPER_WAIT_MS} 'tasklist /FI "IMAGENAME eq ${APP_EXE}" /NH /FO CSV'
  Pop $0
  Pop $1
  ${StrStr} $2 $1 '"${APP_EXE}"'
  ${If} $0 == "timeout"
  ${OrIf} $0 == "error"
  ${OrIf} $2 == ""
    Push 0
  ${Else}
    Push 1
  ${EndIf}
FunctionEnd

; Pushes 0 once no copy of the app runs, or 1 if one still does after $R8 milliseconds. Also
; bounded by its passes (each sleeps 250 ms), should the clock not be read.
Function WaitForAppEnd
  StrCpy $3 0
  StrCpy $5 0
  System::Call 'kernel32::GetTickCount() i .r3'
  ${Do}
    Call AppRunning
    Pop $0
    ${If} $0 == 0
      ${ExitDo}
    ${EndIf}
    StrCpy $4 0
    System::Call 'kernel32::GetTickCount() i .r4'
    IntOp $4 $4 - $3
    IntOp $5 $5 + 250
    ${If} $4 >= $R8
    ${OrIf} $5 >= $R8
      ${ExitDo}
    ${EndIf}
    Sleep 250
  ${Loop}
  Push $0
FunctionEnd

; Puts the new program, written whole beside the old one as ${APP_EXE}.new, in the old one's
; place, and pushes 1 once it is there, else 0. Its bytes are on the disk first (the flush), then
; one call swaps it in and comes back when that is on the disk too (9: replace, write through).
; So whatever ends this installer, or the PC, the program there is the old one or the new one,
; never part of one. Tried for about 10 s: a virus scanner may hold either file for a moment.
Function PutInPlace
  StrCpy $1 0
  ${Do}
    StrCpy $2 0
    ; Opened for writing (0x40000000), shared with everyone (7), only if it is there (3).
    System::Call 'kernel32::CreateFileW(w "$INSTDIR\${APP_EXE}.new", i 0x40000000, i 7, p 0, i 3, i 0, p 0) p .r3'
    ${If} $3 <> -1
      System::Call 'kernel32::FlushFileBuffers(p r3) i .r2'
      System::Call 'kernel32::CloseHandle(p r3)'
    ${EndIf}
    ${If} $2 <> 0
      StrCpy $2 0
      ; A read-only program can't be replaced. File took that mark off by itself.
      SetFileAttributes "$INSTDIR\${APP_EXE}" NORMAL
      System::Call 'kernel32::MoveFileExW(w "$INSTDIR\${APP_EXE}.new", w "$INSTDIR\${APP_EXE}", i 9) i .r2'
    ${EndIf}
    ${If} $2 <> 0
      ${ExitDo}
    ${EndIf}
    IntOp $1 $1 + 1
    ${If} $1 >= 40
      ${ExitDo}
    ${EndIf}
    Sleep 250
  ${Loop}
  ${If} $2 <> 0
    Push 1
  ${Else}
    Push 0
  ${EndIf}
FunctionEnd

Section "Install"
  ; An upgrade can't replace the program while it's running. Ending it outright cuts short
  ; what its end saves and says (C57), so a running copy is given the chance to end by itself:
  ; - Quiet (/S, how the app updates itself: it starts this installer, then ends): wait up
  ;   to APP_END_WAIT_MS, then end a copy still running outright, so one that hangs is still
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
  ; A taskkill that does not finish in time is ended; the install goes on, as it always has.
  nsExec::Exec /TIMEOUT=${HELPER_WAIT_MS} 'taskkill /IM "${APP_EXE}" /F'
  Pop $0
  Sleep 400

  SetOutPath "$INSTDIR"
  ; Never over the program itself: see PutInPlace. A full disk ends the install in File, a file
  ; that can't be made sets the error flag; either way the version there before is untouched. One
  ; left by an install that was cut short goes first, so it is never taken for this one.
  Delete "$INSTDIR\${APP_EXE}.new"
  ClearErrors
  File "/oname=${APP_EXE}.new" "../target/x86_64-pc-windows-msvc/release/nexus-music.exe"
  ${If} ${Errors}
    StrCpy $0 0
  ${Else}
    Call PutInPlace
    Pop $0
  ${EndIf}
  ${If} $0 <> 1
    MessageBox MB_OK|MB_ICONSTOP "${APP_NAME} couldn't be installed: the new program couldn't be put in place. A version that was installed before is still there, unchanged.$\n$\nRestart the PC, then run this installer again." /SD IDOK
    Abort
  ${EndIf}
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
; open what is installed then.
Function Relaunch
  ${GetParameters} $R0
  ClearErrors
  ${GetOptions} $R0 "/RELAUNCH" $R1
  IfErrors no_relaunch
  Exec '"$INSTDIR\${APP_EXE}"'
  no_relaunch:
FunctionEnd

Function .onInstSuccess
  Call Relaunch
FunctionEnd

; The app has ended for its update: the version that is still there opens again, and offers the
; update as before.
Function .onInstFailed
  Delete "$INSTDIR\${APP_EXE}.new"
  Call Relaunch
FunctionEnd

Section "Uninstall"
  nsExec::Exec /TIMEOUT=${HELPER_WAIT_MS} 'taskkill /IM "${APP_EXE}" /F'
  Pop $0
  Sleep 400

  Delete "$INSTDIR\${APP_EXE}"
  Delete "$INSTDIR\${APP_EXE}.new"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\${APP_NAME}.lnk"
  Delete "$DESKTOP\${APP_NAME}.lnk"
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
  DeleteRegKey HKCU "Software\${APP_NAME}"
  ; Settings and the artwork cache under %APPDATA% and %LOCALAPPDATA% are left in place,
  ; and the saved password stays in Windows Credential Manager until removed there.
SectionEnd
