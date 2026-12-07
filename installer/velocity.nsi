; Velocity Browser installer (NSIS 3).
;
; Build (from the repository root, after `cargo build --release`):
;
;   makensis /DVERSION=0.1.26 /DBIN_DIR=target\release installer\velocity.nsi
;
; BIN_DIR is the folder that contains velocity.exe. If WebView2Loader.dll is
; present there (GNU toolchain builds) it is installed next to the executable;
; MSVC builds link the loader statically and do not need it.
;
; The installer is per-user (no administrator rights), checks for the
; Microsoft Edge WebView2 Runtime and, if it is missing, downloads Microsoft's
; Evergreen bootstrapper from Microsoft and runs it. No Microsoft binaries are
; bundled with this installer.

Unicode true
!ifdef UNCOMPRESSED
  ; Only for the build's check of the message texts
  ; (scripts/check-installer-strings.py): it looks for them in the compiled
  ; file, where they must then be stored as they are.
  SetCompress off
!else
  SetCompressor /SOLID lzma
!endif
RequestExecutionLevel user

!ifndef VERSION
  !define VERSION "0.1.63"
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
; Client id of the WebView2 Runtime in Microsoft's EdgeUpdate registry.
!define WV2_CLIENT "{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"
!define WV2_BOOTSTRAPPER_URL "https://go.microsoft.com/fwlink/p/?LinkId=2124703"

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
LangString MsgWv2Missing ${LANG_ENGLISH} "The Microsoft Edge WebView2 Runtime is required and is not installed.$\r$\n$\r$\nDownload and install it from Microsoft now?"
LangString MsgWv2Failed ${LANG_ENGLISH} "The WebView2 Runtime could not be installed automatically.$\r$\nInstall it from https://developer.microsoft.com/microsoft-edge/webview2/ and start ${PRODUCT} again."
LangString MsgKeepData ${LANG_ENGLISH} "Also delete your browsing data (profiles, history, bookmarks, saved proxies)?$\r$\n$\r$\nChoose No to keep it for a later installation."

; The Russian texts. They live in a file of their own because of its
; encoding: this script is plain ASCII, which every makensis reads the same
; way, and the texts are UTF-8, which is said here. (A script without a byte
; order mark is otherwise read in the code page of the machine that builds
; it - and UTF-8 Cyrillic read as a one-byte code page comes out as garbage.)
!include /CHARSET=UTF8 "lang-ru.nsh"

; Sets $0 to the installed WebView2 Runtime version, or "" if absent.
; The runtime registers itself per machine (64- or 32-bit hive) or per user.
!macro DetectWebView2
  StrCpy $0 ""
  SetRegView 64
  ReadRegStr $0 HKLM "SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\${WV2_CLIENT}" "pv"
  ${If} $0 == ""
    ReadRegStr $0 HKLM "SOFTWARE\Microsoft\EdgeUpdate\Clients\${WV2_CLIENT}" "pv"
  ${EndIf}
  ${If} $0 == ""
    ReadRegStr $0 HKCU "Software\Microsoft\EdgeUpdate\Clients\${WV2_CLIENT}" "pv"
  ${EndIf}
  ${If} $0 == "0.0.0.0"
    StrCpy $0 ""
  ${EndIf}
!macroend

; Waits until velocity.exe can be replaced (i.e. the browser is not running).
!macro WaitForBrowserExit
  retry_open:
    ${If} ${FileExists} "$INSTDIR\${EXE}"
      ClearErrors
      FileOpen $1 "$INSTDIR\${EXE}" a
      ${If} ${Errors}
        MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "$(MsgRunning)" IDRETRY retry_open
        Abort
      ${EndIf}
      FileClose $1
    ${EndIf}
!macroend

; Pass /DCEF_ENGINE when BIN_DIR contains the staged Chromium runtime.
!ifdef CEF_ENGINE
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
!endif

Section "Install"
  SetOutPath "$INSTDIR"
  !insertmacro WaitForBrowserExit

  File "${BIN_DIR}\${EXE}"
  !ifdef CEF_ENGINE
    !insertmacro CefRuntimeFiles InstallRuntimeFile
    SetOutPath "$INSTDIR\locales"
    File "${BIN_DIR}\locales\*.pak"
    SetOutPath "$INSTDIR"
  !else
  ; Only GNU-toolchain builds have the loader as a separate file.
  !if /FileExists "${BIN_DIR}\WebView2Loader.dll"
    File "${BIN_DIR}\WebView2Loader.dll"
  !endif
  !endif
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

!ifndef CEF_ENGINE
Section "WebView2 Runtime"
  !insertmacro DetectWebView2
  ${If} $0 != ""
    DetailPrint "WebView2 Runtime $0 is installed."
  ${Else}
    DetailPrint "WebView2 Runtime not found."
    ${IfNot} ${Silent}
      MessageBox MB_YESNO|MB_ICONQUESTION "$(MsgWv2Missing)" IDYES download_runtime
      Goto runtime_done
    ${EndIf}
    download_runtime:
      DetailPrint "Downloading the WebView2 Runtime bootstrapper from Microsoft..."
      ; PowerShell ships with every supported Windows version; it is used here
      ; because NSIS has no built-in HTTPS download. It is started by its full
      ; path in the system directory - never by name, which Windows would
      ; also look up in the folder the installer was started from.
      ; What was downloaded is run only if Windows confirms that it carries a
      ; valid signature of Microsoft; otherwise the file is deleted and the
      ; step fails (exit code 3).
      nsExec::ExecToLog `"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "$$ProgressPreference='SilentlyContinue'; [Net.ServicePointManager]::SecurityProtocol=[Net.SecurityProtocolType]::Tls12; $$f='$PLUGINSDIR\MicrosoftEdgeWebview2Setup.exe'; Invoke-WebRequest -UseBasicParsing -Uri '${WV2_BOOTSTRAPPER_URL}' -OutFile $$f; $$s=Get-AuthenticodeSignature -LiteralPath $$f; if ($$s.Status -ne 'Valid' -or $$s.SignerCertificate.Subject -notlike '*O=Microsoft Corporation*') { Remove-Item -LiteralPath $$f -Force; exit 3 }"`
      Pop $1
      ${If} $1 == "0"
      ${AndIf} ${FileExists} "$PLUGINSDIR\MicrosoftEdgeWebview2Setup.exe"
        DetailPrint "Installing the WebView2 Runtime..."
        ExecWait '"$PLUGINSDIR\MicrosoftEdgeWebview2Setup.exe" /silent /install' $1
        !insertmacro DetectWebView2
      ${EndIf}
      ${If} $0 == ""
        ${IfNot} ${Silent}
          MessageBox MB_OK|MB_ICONEXCLAMATION "$(MsgWv2Failed)"
        ${EndIf}
      ${Else}
        DetailPrint "WebView2 Runtime $0 installed."
      ${EndIf}
    runtime_done:
  ${EndIf}
SectionEnd

!endif

Function .onInit
  InitPluginsDir
FunctionEnd

Section "Uninstall"
  !insertmacro WaitForBrowserExit
  Delete "$INSTDIR\${EXE}"
  !ifdef CEF_ENGINE
    !insertmacro CefRuntimeFiles RemoveRuntimeFile
    Delete "$INSTDIR\locales\*.pak"
    RMDir "$INSTDIR\locales"
  !else
    Delete "$INSTDIR\WebView2Loader.dll"
  !endif
  Delete "$INSTDIR\LICENSES-THIRD-PARTY.txt"
  Delete "$INSTDIR\uninstall.exe"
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
