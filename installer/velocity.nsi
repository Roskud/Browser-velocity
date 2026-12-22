; Velocity Browser installer (NSIS 3).
;
; Build (from the repository root, after `cargo build --release` with CEF
; runtime files staged alongside velocity.exe):
;
;   makensis /DVERSION=0.1.69 /DBIN_DIR=target\release installer\velocity.nsi
;
; BIN_DIR is the folder that contains velocity.exe and the bundled Chromium/CEF
; runtime files (libcef.dll, chrome_elf.dll, *.pak, *.bin, *.dat, locales/).
;
; The installer is per-user (no administrator rights) and bundles the CEF
; runtime directly.

Unicode true
!ifdef UNCOMPRESSED
  ; Only for the build's check of the message texts
  ; (scripts/check-installer-strings.py): it looks for them in the compiled
  ; file, where they must then be stored as they are.
  SetCompress off
!else
  SetCompressor /SOLID lzma
  SetCompressorDictSize 32
!endif
RequestExecutionLevel user

!ifndef VERSION
  !define VERSION "0.4.6"
!endif
!ifndef BIN_DIR
  !define BIN_DIR "..\target\release"
!endif
!ifndef OUT_FILE
  !define OUT_FILE "VelocityBrowser-${VERSION}-setup.exe"
!endif

; Code signing (see docs/CODE_SIGNING.md). When the build has a certificate,
; it passes the command that signs a file (scripts/sign-windows.ps1) as
; SIGN_COMMAND: the uninstaller is signed before it is packed into the
; installer, and the installer once it is complete. The command must succeed:
; an unsigned file is not passed off as a signed build.
!ifdef SIGN_COMMAND
  !uninstfinalize '${SIGN_COMMAND} "%1"' = 0
  !finalize '${SIGN_COMMAND} "%1"' = 0
!endif

!define PRODUCT "Velocity Browser"
!define PUBLISHER "Velocity Browser contributors"
!define EXE "velocity.exe"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\VelocityBrowser"

Name "${PRODUCT}"
OutFile "${OUT_FILE}"
InstallDir "$LOCALAPPDATA\Programs\Velocity Browser"
InstallDirRegKey HKCU "${UNINST_KEY}" "InstallLocation"
ShowInstDetails show
ShowUnInstDetails show
BrandingText "${PRODUCT} ${VERSION}"

VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "${PRODUCT}"
VIAddVersionKey "CompanyName" "${PUBLISHER}"
VIAddVersionKey "FileDescription" "${PRODUCT} Setup"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "Copyright (c) ${PUBLISHER}"

!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "FileFunc.nsh"

!define MUI_ICON "..\assets\icons\velocity.ico"
!define MUI_UNICON "..\assets\icons\velocity.ico"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN "$INSTDIR\${EXE}"
!define MUI_FINISHPAGE_RUN_TEXT "Launch ${PRODUCT}"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "Russian"

LangString MsgRunning ${LANG_ENGLISH} "${PRODUCT} is running. Close it and click Retry, or click Cancel to abort."
LangString MsgKeepData ${LANG_ENGLISH} "Also delete your browsing data (profiles, history, bookmarks, saved proxies)?$\r$\n$\r$\nChoose No to keep it for a later installation."

; The Russian texts. They live in a file of their own because of its
; encoding: this script is plain ASCII, which every makensis reads the same
; way, and the texts are UTF-8, which is said here. (A script without a byte
; order mark is otherwise read in the code page of the machine that builds
; it - and UTF-8 Cyrillic read as a one-byte code page comes out as garbage.)
!include /CHARSET=UTF8 "lang-ru.nsh"

; Waits until velocity.exe can be replaced (i.e. the browser is not running).
!macro WaitForBrowserExit
  retry_open:
    ${If} ${FileExists} "$INSTDIR\${EXE}"
      ClearErrors
      FileOpen $1 "$INSTDIR\${EXE}" a
      ${If} ${Errors}
        ; Silent updates and removals must never wait for an invisible prompt.
        ${If} ${Silent}
          SetErrorLevel 32 ; ERROR_SHARING_VIOLATION
          Quit
        ${EndIf}
        MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "$(MsgRunning)" IDRETRY retry_open
        Abort
      ${EndIf}
      FileClose $1
    ${EndIf}
!macroend

; Bundled Chromium/CEF runtime files from BIN_DIR.
!macro CefRuntimeFiles action
  !insertmacro ${action} "libcef.dll"
  !insertmacro ${action} "chrome_elf.dll"
  !insertmacro ${action} "d3dcompiler_47.dll"
  !insertmacro ${action} "dxcompiler.dll"
  !insertmacro ${action} "vk_swiftshader.dll"
  !insertmacro ${action} "vulkan-1.dll"
  !insertmacro ${action} "vk_swiftshader_icd.json"
  !insertmacro ${action} "chrome_100_percent.pak"
  !insertmacro ${action} "chrome_200_percent.pak"
  !insertmacro ${action} "resources.pak"
  !insertmacro ${action} "icudtl.dat"
  !insertmacro ${action} "v8_context_snapshot.bin"
  !insertmacro ${action} "CREDITS.html"
!macroend
!macro InstallRuntimeFile name
  File "${BIN_DIR}\${name}"
!macroend
!macro RemoveRuntimeFile name
  Delete "$INSTDIR\${name}"
!macroend

Section "Install"
  SetOutPath "$INSTDIR"
  !insertmacro WaitForBrowserExit

  File "${BIN_DIR}\${EXE}"
  !insertmacro CefRuntimeFiles InstallRuntimeFile
  SetOutPath "$INSTDIR\locales"
  File "${BIN_DIR}\locales\en-US.pak"
  File "${BIN_DIR}\locales\ru.pak"
  File "${BIN_DIR}\locales\uk.pak"
  !if /FileExists "${BIN_DIR}\locales\en-GB.pak"
    File "${BIN_DIR}\locales\en-GB.pak"
  !endif
  SetOutPath "$INSTDIR"
  File /oname=LICENSES-THIRD-PARTY.txt "..\THIRD-PARTY-NOTICES.md"
  WriteUninstaller "$INSTDIR\uninstall.exe"

  CreateDirectory "$SMPROGRAMS\${PRODUCT}"
  CreateShortcut "$SMPROGRAMS\${PRODUCT}\${PRODUCT}.lnk" "$INSTDIR\${EXE}"
  CreateShortcut "$SMPROGRAMS\${PRODUCT}\Uninstall ${PRODUCT}.lnk" "$INSTDIR\uninstall.exe"
  CreateShortcut "$DESKTOP\${PRODUCT}.lnk" "$INSTDIR\${EXE}"

  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "${PRODUCT}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "${PUBLISHER}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\${EXE}"
  WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINST_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $2 $3 $4
  IntFmt $2 "0x%08X" $2
  WriteRegDWORD HKCU "${UNINST_KEY}" "EstimatedSize" "$2"
  ; Velocity as a browser Windows can make the default, for this user: the
  ; choice itself is the user's, in Windows Settings. The browser writes the
  ; same values again when asked to become the default, and a test keeps the
  ; two the same (src/app/default_browser.rs).
  WriteRegStr HKCU "Software\Classes\VelocityURL" "" "Velocity Browser URL"
  WriteRegStr HKCU "Software\Classes\VelocityURL" "FriendlyTypeName" "Velocity Browser URL"
  WriteRegStr HKCU "Software\Classes\VelocityURL\Application" "ApplicationName" "Velocity Browser"
  WriteRegStr HKCU "Software\Classes\VelocityURL\Application" "ApplicationIcon" '"$INSTDIR\velocity.exe",0'
  WriteRegStr HKCU "Software\Classes\VelocityURL\Application" "ApplicationDescription" "A fast, privacy-focused browser"
  WriteRegStr HKCU "Software\Classes\VelocityURL\DefaultIcon" "" '"$INSTDIR\velocity.exe",0'
  WriteRegStr HKCU "Software\Classes\VelocityURL\shell\open\command" "" '"$INSTDIR\velocity.exe" -- "%1"'
  WriteRegStr HKCU "Software\Clients\StartMenuInternet\VelocityBrowser" "" "Velocity Browser"
  WriteRegStr HKCU "Software\Clients\StartMenuInternet\VelocityBrowser\DefaultIcon" "" '"$INSTDIR\velocity.exe",0'
  WriteRegStr HKCU "Software\Clients\StartMenuInternet\VelocityBrowser\shell\open\command" "" '"$INSTDIR\velocity.exe"'
  WriteRegStr HKCU "Software\Clients\StartMenuInternet\VelocityBrowser\Capabilities" "ApplicationName" "Velocity Browser"
  WriteRegStr HKCU "Software\Clients\StartMenuInternet\VelocityBrowser\Capabilities" "ApplicationIcon" '"$INSTDIR\velocity.exe",0'
  WriteRegStr HKCU "Software\Clients\StartMenuInternet\VelocityBrowser\Capabilities" "ApplicationDescription" "A fast, privacy-focused browser"
  WriteRegStr HKCU "Software\Clients\StartMenuInternet\VelocityBrowser\Capabilities\StartMenu" "StartMenuInternet" "VelocityBrowser"
  WriteRegStr HKCU "Software\Clients\StartMenuInternet\VelocityBrowser\Capabilities\URLAssociations" "http" "VelocityURL"
  WriteRegStr HKCU "Software\Clients\StartMenuInternet\VelocityBrowser\Capabilities\URLAssociations" "https" "VelocityURL"
  WriteRegStr HKCU "Software\RegisteredApplications" "Velocity Browser" "Software\Clients\StartMenuInternet\VelocityBrowser\Capabilities"
  ; Tell the shell that what opens what has changed (SHCNE_ASSOCCHANGED).
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
SectionEnd

Function .onInit
  InitPluginsDir
FunctionEnd

Function un.RemoveOldFiles
  Exch $R0 ; directory to scan
  Exch
  Exch $R1 ; remaining directory depth (3 = root, matching delta.rs safe_path)
  Push $R2
  Push $R3
  Push $R4
  Delete "$R0\*.velocity-old"
  IntCmp $R1 0 done done
  IntOp $R1 $R1 - 1
  FindFirst $R2 $R3 "$R0\*"
  loop:
    StrCmp $R3 "" done_find
    StrCmp $R3 "." next
    StrCmp $R3 ".." next
    ${If} ${FileExists} "$R0\$R3\*.*"
      ${If} $R3 != ".velocity-update"
        ; Skip symlinks and junctions so uninstall never leaves INSTDIR.
        System::Call 'kernel32::GetFileAttributesW(w "$R0\$R3") i .R4'
        ${If} $R4 != -1
          IntOp $R4 $R4 & 0x400 ; FILE_ATTRIBUTE_REPARSE_POINT
          ${If} $R4 == 0
            Push $R1
            Push "$R0\$R3"
            Call un.RemoveOldFiles
          ${EndIf}
        ${EndIf}
      ${EndIf}
    ${EndIf}
  next:
    FindNext $R2 $R3
    Goto loop
  done_find:
    FindClose $R2
  done:
    Pop $R4
    Pop $R3
    Pop $R2
    Pop $R1
    Pop $R0
FunctionEnd

Section "Uninstall"
  !insertmacro WaitForBrowserExit
  Delete "$INSTDIR\${EXE}"
  !insertmacro CefRuntimeFiles RemoveRuntimeFile
  Delete "$INSTDIR\locales\*.pak"
  Delete "$INSTDIR\LICENSES-THIRD-PARTY.txt"
  Delete "$INSTDIR\uninstall.exe"
  ; What an update by changed files left: files set aside (up to depth 3,
  ; matching src/update/delta.rs), an unfinished staging folder, and the note
  ; of a failed update.
  Push 3
  Push "$INSTDIR"
  Call un.RemoveOldFiles
  RMDir "$INSTDIR\locales"
  RMDir /r "$INSTDIR\.velocity-update"
  Delete "$INSTDIR\.velocity-update-failed"
  RMDir "$INSTDIR"

  Delete "$SMPROGRAMS\${PRODUCT}\${PRODUCT}.lnk"
  Delete "$SMPROGRAMS\${PRODUCT}\Uninstall ${PRODUCT}.lnk"
  RMDir "$SMPROGRAMS\${PRODUCT}"
  Delete "$DESKTOP\${PRODUCT}.lnk"
  DeleteRegKey HKCU "${UNINST_KEY}"
  ; Its registration as a browser (see the install section).
  DeleteRegKey HKCU "Software\Classes\VelocityURL"
  DeleteRegKey HKCU "Software\Clients\StartMenuInternet\VelocityBrowser"
  DeleteRegValue HKCU "Software\RegisteredApplications" "Velocity Browser"
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'

  ; Browsing data is only removed when the user explicitly asks for it.
  ${IfNot} ${Silent}
    MessageBox MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON2 "$(MsgKeepData)" IDNO keep_data
    RMDir /r "$LOCALAPPDATA\Velocity Browser"
    keep_data:
  ${EndIf}
SectionEnd
