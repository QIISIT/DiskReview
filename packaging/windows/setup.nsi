Unicode true
Name "DiskReview"
OutFile "${APP_SETUP}"
InstallDir "$LOCALAPPDATA\Programs\DiskReview"
InstallDirRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\DiskReview" "InstallLocation"
RequestExecutionLevel user
VIProductVersion "${APP_VERSION}.0"
VIAddVersionKey "ProductName" "DiskReview"
VIAddVersionKey "FileDescription" "DiskReview Setup"
VIAddVersionKey "FileVersion" "${APP_VERSION}"
VIAddVersionKey "ProductVersion" "${APP_VERSION}"
VIAddVersionKey "LegalCopyright" "DiskReview contributors"
SetCompressor /SOLID lzma

!include "MUI2.nsh"
!include "x64.nsh"
!define REG_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\DiskReview"

Var InstallerMutex

!macro LockInstaller
    System::Call 'kernel32::CreateMutexW(p 0, i 1, w "Local\DiskReviewSetup") p.r0 ?e'
    Pop $1
    StrCpy $InstallerMutex $0
    ${If} $0 == 0
    ${OrIf} $1 == 183
        MessageBox MB_ICONSTOP "Другая установка DiskReview уже выполняется." /SD IDOK
        SetErrorLevel 1
        Abort
    ${EndIf}
!macroend

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "Russian"

Function .onInit
    SetShellVarContext current
    ${IfNot} ${RunningX64}
        MessageBox MB_ICONSTOP "DiskReview требует 64-разрядную Windows."
        SetErrorLevel 1
        Abort
    ${EndIf}
    !insertmacro LockInstaller
FunctionEnd

Function un.onInit
    SetShellVarContext current
    !insertmacro LockInstaller
FunctionEnd

Section "DiskReview"
    SetOutPath "$INSTDIR"
    ClearErrors
    ; Recover the old executable first if an interrupted replacement left it in the backup.
    IfFileExists "$INSTDIR\DiskReview.previous.exe" 0 stage
    IfFileExists "$INSTDIR\DiskReview.exe" remove_backup
    Rename "$INSTDIR\DiskReview.previous.exe" "$INSTDIR\DiskReview.exe"
    IfErrors install_failed
    Goto stage
remove_backup:
    Delete "$INSTDIR\DiskReview.previous.exe"
    IfErrors install_failed
stage:
    File /oname=DiskReview.update.exe "${APP_FILE}"
    File /oname=LICENSE.txt "${APP_LICENSE}"
    File /oname=LICENSE-Lucide.txt "${ICON_LICENSE}"
    WriteUninstaller "$INSTDIR\Uninstall.exe"
    IfErrors install_failed

replace_executable:
    ClearErrors
    IfFileExists "$INSTDIR\DiskReview.exe" 0 first_install
    System::Call 'kernel32::ReplaceFileW(w "$INSTDIR\DiskReview.exe", w "$INSTDIR\DiskReview.update.exe", w "$INSTDIR\DiskReview.previous.exe", i 0, p 0, p 0) i.r0'
    StrCmp $0 1 installed
    IfFileExists "$INSTDIR\DiskReview.exe" retry
    Rename "$INSTDIR\DiskReview.previous.exe" "$INSTDIR\DiskReview.exe"
    IfErrors recovery_failed
retry:
    MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "Закройте все окна DiskReview и повторите замену программы." /SD IDCANCEL IDRETRY replace_executable
    Goto install_failed
first_install:
    Rename "$INSTDIR\DiskReview.update.exe" "$INSTDIR\DiskReview.exe"
    IfErrors install_failed
installed:
    Delete "$INSTDIR\DiskReview.previous.exe"
    CreateDirectory "$SMPROGRAMS\DiskReview"
    CreateShortCut "$SMPROGRAMS\DiskReview\DiskReview.lnk" "$INSTDIR\DiskReview.exe"
    WriteRegStr HKCU "${REG_KEY}" "DisplayName" "DiskReview"
    WriteRegStr HKCU "${REG_KEY}" "DisplayVersion" "${APP_VERSION}"
    WriteRegStr HKCU "${REG_KEY}" "DisplayIcon" "$INSTDIR\DiskReview.exe"
    WriteRegStr HKCU "${REG_KEY}" "InstallLocation" "$INSTDIR"
    WriteRegStr HKCU "${REG_KEY}" "UninstallString" '$\"$INSTDIR\Uninstall.exe$\"'
    WriteRegDWORD HKCU "${REG_KEY}" "NoModify" 1
    WriteRegDWORD HKCU "${REG_KEY}" "NoRepair" 1
    Goto done
install_failed:
    Delete "$INSTDIR\DiskReview.update.exe"
    MessageBox MB_ICONSTOP "Не удалось записать новую версию DiskReview." /SD IDOK
    SetErrorLevel 1
    Abort
recovery_failed:
    MessageBox MB_ICONSTOP "Предыдущая версия сохранена в DiskReview.previous.exe." /SD IDOK
    SetErrorLevel 1
    Abort
done:
SectionEnd

Section "Uninstall"
    Delete "$SMPROGRAMS\DiskReview\DiskReview.lnk"
    RMDir "$SMPROGRAMS\DiskReview"
    Delete "$INSTDIR\DiskReview.exe"
    Delete "$INSTDIR\DiskReview.update.exe"
    Delete "$INSTDIR\DiskReview.previous.exe"
    Delete "$INSTDIR\.diskreview-update-result"
    Delete "$INSTDIR\LICENSE.txt"
    Delete "$INSTDIR\LICENSE-Lucide.txt"
    Delete "$INSTDIR\Uninstall.exe"
    RMDir "$INSTDIR"
    DeleteRegKey HKCU "${REG_KEY}"
SectionEnd
