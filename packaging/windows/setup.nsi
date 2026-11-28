Unicode true
Name "DiskReview"
OutFile "${APP_SETUP}"
InstallDir "$LOCALAPPDATA\Programs\DiskReview"
InstallDirRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\DiskReview" "InstallLocation"
RequestExecutionLevel user
SetCompressor /SOLID lzma

!include "MUI2.nsh"
!include "x64.nsh"
!define REG_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\DiskReview"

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
        Abort
    ${EndIf}
FunctionEnd

Function un.onInit
    SetShellVarContext current
FunctionEnd

Section "DiskReview"
    SetOutPath "$INSTDIR"
    File /oname=DiskReview.exe "${APP_FILE}"
    File /oname=LICENSE.txt "${APP_LICENSE}"
    File /oname=LICENSE-Lucide.txt "${ICON_LICENSE}"
    WriteUninstaller "$INSTDIR\Uninstall.exe"
    CreateDirectory "$SMPROGRAMS\DiskReview"
    CreateShortCut "$SMPROGRAMS\DiskReview\DiskReview.lnk" "$INSTDIR\DiskReview.exe"
    WriteRegStr HKCU "${REG_KEY}" "DisplayName" "DiskReview"
    WriteRegStr HKCU "${REG_KEY}" "DisplayVersion" "${APP_VERSION}"
    WriteRegStr HKCU "${REG_KEY}" "DisplayIcon" "$INSTDIR\DiskReview.exe"
    WriteRegStr HKCU "${REG_KEY}" "InstallLocation" "$INSTDIR"
    WriteRegStr HKCU "${REG_KEY}" "UninstallString" '$\"$INSTDIR\Uninstall.exe$\"'
    WriteRegDWORD HKCU "${REG_KEY}" "NoModify" 1
    WriteRegDWORD HKCU "${REG_KEY}" "NoRepair" 1
SectionEnd

Section "Uninstall"
    Delete "$SMPROGRAMS\DiskReview\DiskReview.lnk"
    RMDir "$SMPROGRAMS\DiskReview"
    Delete "$INSTDIR\DiskReview.exe"
    Delete "$INSTDIR\LICENSE.txt"
    Delete "$INSTDIR\LICENSE-Lucide.txt"
    Delete "$INSTDIR\Uninstall.exe"
    RMDir "$INSTDIR"
    DeleteRegKey HKCU "${REG_KEY}"
SectionEnd
