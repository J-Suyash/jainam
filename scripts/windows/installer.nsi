; Jainam Book House — per-user Windows installer.
;
; Build with NSIS 3.x:
;   makensis /DAPP_VERSION=<label> /DAPP_VERSION_NUM=<x.y.z.n> \
;            /DSTAGE=<stage-dir> /DOUTFILE=<installer.exe> installer.nsi
;
; Installs under %LOCALAPPDATA%\Programs by default (no admin), offers an
; install-location page, Desktop and Start-menu shortcuts, and an uninstaller.
; Business data in %LOCALAPPDATA%\JainamBookHouse is never removed.

Unicode true
!include "MUI2.nsh"
!include "LogicLib.nsh"

!ifndef APP_VERSION
  !define APP_VERSION "0.1.0-alpha.5"
!endif
!ifndef APP_VERSION_NUM
  !define APP_VERSION_NUM "0.1.0.5"
!endif
!ifndef STAGE
  !define STAGE "stage"
!endif
!ifndef OUTFILE
  !define OUTFILE "jainam-book-house-setup.exe"
!endif

!define APP_NAME "Jainam Book House"
!define APP_EXE "jainam-inventory.exe"
!define APP_PUBLISHER "Jainam Book House"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\JainamBookHouse"
!define STARTMENU_DIR "$SMPROGRAMS\Jainam Book House"
!define DATA_DIR "$LOCALAPPDATA\JainamBookHouse"

Name "${APP_NAME} ${APP_VERSION}"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\Programs\Jainam Book House"
InstallDirRegKey HKCU "${UNINST_KEY}" "InstallLocation"

RequestExecutionLevel user
SetCompressor /SOLID lzma
SetCompressorDictSize 64
BrandingText "${APP_NAME} ${APP_VERSION}"
ShowInstDetails show
ShowUninstDetails show

VIProductVersion "${APP_VERSION_NUM}"
VIAddVersionKey "ProductName" "${APP_NAME}"
VIAddVersionKey "ProductVersion" "${APP_VERSION}"
VIAddVersionKey "FileVersion" "${APP_VERSION}"
VIAddVersionKey "FileDescription" "${APP_NAME} installer"
VIAddVersionKey "CompanyName" "${APP_PUBLISHER}"
VIAddVersionKey "LegalCopyright" "Jainam Book House"

!define MUI_ABORTWARNING
!define MUI_WELCOMEPAGE_TITLE "Install ${APP_NAME}"
!define MUI_WELCOMEPAGE_TEXT "This installs the offline purchase-entry application. Existing business data is not overwritten. Windows 10 or 11, 64-bit, is required."
!insertmacro MUI_PAGE_WELCOME

!define MUI_DIRECTORYPAGE_TEXT_TOP "Choose where to install the application. Business data is stored separately in $LOCALAPPDATA\JainamBookHouse and is kept when you uninstall."
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_INSTFILES

!define MUI_FINISHPAGE_RUN "$INSTDIR\${APP_EXE}"
!define MUI_FINISHPAGE_RUN_TEXT "Launch ${APP_NAME}"
!define MUI_FINISHPAGE_LINK "Open the application data folder"
!define MUI_FINISHPAGE_LINK_LOCATION "${DATA_DIR}"
!insertmacro MUI_PAGE_FINISH

!define MUI_UNCONFIRMPAGE_TEXT_TOP "This removes the application and its shortcuts only. Your local database in $LOCALAPPDATA\JainamBookHouse is kept. Back up your data before uninstalling if you are unsure."
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Function .onInit
  SetShellVarContext current
FunctionEnd

Function un.onInit
  SetShellVarContext current
FunctionEnd

; Refuse an unwritable install folder early instead of failing halfway through.
Function .onVerifyInstDir
  ClearErrors
  CreateDirectory "$INSTDIR"
  IfErrors 0 done
  MessageBox MB_OK|MB_ICONEXCLAMATION "The selected folder cannot be created. Choose a folder you are allowed to write to."
  Abort
done:
FunctionEnd

Section "Application (required)" SEC_APP
  SectionIn RO
  SetShellVarContext current

  ; Remove previous shortcut instances first; optional sections recreate them.
  Delete "$DESKTOP\Jainam Book House.lnk"
  Delete "${STARTMENU_DIR}\Jainam Book House.lnk"
  Delete "${STARTMENU_DIR}\Uninstall.lnk"

  SetOutPath "$INSTDIR"
  File /r "${STAGE}\*.*"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  CreateDirectory "${DATA_DIR}"

  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "${APP_NAME}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${APP_VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "${APP_PUBLISHER}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\${APP_EXE}"
  WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "${UNINST_KEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
SectionEnd

Section "Desktop shortcut" SEC_DESKTOP
  SetShellVarContext current
  CreateShortCut "$DESKTOP\Jainam Book House.lnk" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\${APP_EXE}" 0
SectionEnd

Section "Start Menu shortcut" SEC_STARTMENU
  SetShellVarContext current
  CreateDirectory "${STARTMENU_DIR}"
  CreateShortCut "${STARTMENU_DIR}\Jainam Book House.lnk" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\${APP_EXE}" 0
  CreateShortCut "${STARTMENU_DIR}\Uninstall.lnk" "$INSTDIR\Uninstall.exe"
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_APP} "The application and required files. This part cannot be deselected."
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_DESKTOP} "Create a shortcut on the current user's Desktop."
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_STARTMENU} "Create shortcuts in the current user's Start menu."
!insertmacro MUI_FUNCTION_DESCRIPTION_END

Section "Uninstall"
  SetShellVarContext current

  Delete "$DESKTOP\Jainam Book House.lnk"
  Delete "${STARTMENU_DIR}\Jainam Book House.lnk"
  Delete "${STARTMENU_DIR}\Uninstall.lnk"
  RMDir "${STARTMENU_DIR}"

  ; Remove only application-owned files; the data directory is untouched.
  Delete "$INSTDIR\${APP_EXE}"
  Delete "$INSTDIR\README-FIRST.txt"
  Delete "$INSTDIR\ATTRIBUTION.txt"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir /r "$INSTDIR\runtime-shaders"
  RMDir "$INSTDIR"

  DeleteRegKey HKCU "${UNINST_KEY}"
SectionEnd
