use super::{Removal, powershell, run_elevated, system_dir};
use crate::maintenance::{Component, Failure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::ffi::OsStr;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::time::Duration;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

const ONEDRIVE_ADMIN: &str = include_str!("scripts/remove-onedrive.ps1");
const CORTANA_ADMIN: &str = include_str!("scripts/remove-cortana.ps1");

pub(super) fn remove(component: Component, elevated: bool) -> Result<Removal, Failure> {
    if elevated {
        return elevated_remove(component).map_err(Failure::from);
    }
    standard_remove(component).map_err(|message| Failure {
        message,
        retry_as_admin: component.admin_effect().map(|_| component),
    })
}

fn elevated_remove(component: Component) -> Result<Removal, String> {
    let script = match component {
        Component::OneDrive => ONEDRIVE_ADMIN,
        Component::Cortana => CORTANA_ADMIN,
        Component::Solitaire => {
            return Err(crate::i18n::text("Удаление с правами администратора недоступно.").into());
        }
    };
    let sid = powershell(
        "[Security.Principal.WindowsIdentity]::GetCurrent().User.Value",
        Some(Duration::from_secs(15)),
        None,
    )
    .map_err(|error| {
        localized_format!(
            "Не удалось определить учётную запись Windows. {error}",
            error = error
        )
    })?;
    if !valid_sid(&sid) {
        return Err(crate::i18n::text("Не удалось подтвердить учётную запись Windows.").into());
    }
    let command = script.replace("__SID__", &sid);
    let utf16 = command
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    let args = format!(
        "-NoLogo -NoProfile -NonInteractive -EncodedCommand {}",
        STANDARD.encode(utf16)
    );
    let exe = system_dir()
        .map_err(|error| error.to_string())?
        .join("WindowsPowerShell/v1.0/powershell.exe");
    let code = run_elevated(&exe, OsStr::new(&args))?;
    elevated_result(component, code)
}

fn valid_sid(sid: &str) -> bool {
    sid.len() < 100
        && sid.strip_prefix("S-1-").is_some_and(|suffix| {
            suffix
                .split('-')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        })
}

fn elevated_result(component: Component, code: u32) -> Result<Removal, String> {
    let name = component.label();
    match code {
        0 => Ok(Removal::verified(localized_format!(
            "PowerShell подтвердил удаление {name}.",
            name = name
        ))),
        3 => Ok(Removal::unconfirmed(localized_format!(
            "{name} уже отсутствует.",
            name = name
        ))),
        4 => Err(localized_format!(
            "Windows защищает пакет {name} или вернула несколько записей.",
            name = name
        )),
        10 => Err(crate::i18n::text(
            "Пользовательская установка OneDrive требует повышения прав в исходной учётной записи.",
        )
        .into()),
        11 => Err(crate::i18n::text(
            "PowerShell не нашёл подходящий деинсталлятор OneDrive с подписью Microsoft.",
        )
        .into()),
        12 => Err(crate::i18n::text("Деинсталлятор Microsoft завершился с ошибкой.").into()),
        13 => Err(localized_format!(
            "{name} по-прежнему зарегистрирован после удаления.",
            name = name
        )),
        14 => Err(localized_format!(
            "Windows отклонила удаление {name} через PowerShell.",
            name = name
        )),
        _ => Err(localized_format!(
            "PowerShell завершился с кодом {code}.",
            code = code
        )),
    }
}

fn standard_remove(component: Component) -> Result<Removal, String> {
    if let Component::OneDrive = component {
        let winget = directories::BaseDirs::new()
            .ok_or(crate::i18n::text("Профиль Windows недоступен."))?
            .data_local_dir()
            .join("Microsoft/WindowsApps/winget.exe");
        if !winget.exists() {
            return Err(crate::i18n::text("WinGet недоступен.").into());
        }
        let package = [
            "--id",
            "Microsoft.OneDrive",
            "--exact",
            "--source",
            "winget",
        ];
        let status = Command::new(&winget)
            .arg("uninstall")
            .args(package)
            .arg("--interactive")
            .status()
            .map_err(|error| {
                localized_format!(
                    "Не удалось запустить удаление OneDrive. {error}",
                    error = error
                )
            })?;
        let code = status.code().unwrap_or(-1) as u32;
        let check = if code == 0 {
            Some(
                Command::new(winget)
                    .arg("list")
                    .args(package)
                    .arg("--disable-interactivity")
                    .creation_flags(CREATE_NO_WINDOW)
                    .output()
                    .map_err(|error| {
                        localized_format!(
                            "Деинсталлятор завершился. Проверка OneDrive недоступна. {error}",
                            error = error
                        )
                    })?
                    .status
                    .code()
                    .unwrap_or(-1) as u32,
            )
        } else {
            None
        };
        return onedrive_result(code, check);
    }
    let id = match component {
        Component::Cortana => "Microsoft.549981C3F5F10",
        Component::Solitaire => "Microsoft.MicrosoftSolitaireCollection",
        Component::OneDrive => unreachable!(),
    };
    let script = format!(
        r#"
        $ErrorActionPreference='Stop'
        $p=@(Get-AppxPackage -Name '{id}' | Where-Object PackageFamilyName -eq '{id}_8wekyb3d8bbwe')
        if(!$p.Count){{ 'absent'; exit 0 }}
        if($p.Count -ne 1 -or $p[0].NonRemovable){{ 'protected'; exit 0 }}
        Remove-AppxPackage -Package $p[0].PackageFullName -ErrorAction Stop
        if(Get-AppxPackage -Name '{id}' | Where-Object PackageFamilyName -eq '{id}_8wekyb3d8bbwe'){{ 'unknown'; exit 0 }}
        'removed'
    "#
    );
    let result = powershell(&script, None, None).map_err(|error| error.to_string())?;
    appx_result(component, result.lines().last().unwrap_or_default())
}

const WINGET_NO_APPLICATIONS_FOUND: u32 = 0x8A150014;

fn onedrive_result(code: u32, check: Option<u32>) -> Result<Removal, String> {
    match (code, check) {
        (0, Some(WINGET_NO_APPLICATIONS_FOUND)) => Ok(Removal::verified(crate::i18n::text("OneDrive удалён."))),
        (0, Some(0)) => Err(
            crate::i18n::text("Деинсталлятор завершился. OneDrive по-прежнему в списке установленных приложений.")
                .into(),
        ),
        (0, Some(code)) => Err(localized_format!(
            "Деинсталлятор завершился. Проверка OneDrive вернула код 0x{code:08X}."
        , code = code)),
        (0, None) => {
            Err(crate::i18n::text("Деинсталлятор завершился. Подтверждение удаления OneDrive недоступно.").into())
        }
        (WINGET_NO_APPLICATIONS_FOUND, _) => {
            Err(crate::i18n::text("WinGet не обнаружил OneDrive. PowerShell может проверить записи установленных программ.").into())
        }
        (0x800704C7 | 0x8A15010C, _) => Ok(Removal::unconfirmed(crate::i18n::text("Удаление OneDrive отменено."))),
        (code, _) => Err(localized_format!(
            "Деинсталлятор OneDrive завершился с кодом 0x{code:08X}."
        , code = code)),
    }
}

fn appx_result(component: Component, status: &str) -> Result<Removal, String> {
    match status {
        "removed" => Ok(Removal::verified(localized_format!(
            "Приложение {} удалено из текущего профиля.",
            component.label()
        ))),
        "absent" => Ok(Removal::unconfirmed(localized_format!(
            "Приложение {} уже отсутствует в текущем профиле.",
            component.label()
        ))),
        "protected" => {
            Err(crate::i18n::text("Пакет защищён Windows или запись неоднозначна.").into())
        }
        _ => Err(crate::i18n::text(
            "Windows не подтвердила удаление. Проверьте список приложений.",
        )
        .into()),
    }
}

#[cfg(test)]
mod component_tests {
    use super::*;

    #[test]
    fn onedrive_reports_absence_after_uninstall_and_errors_for_unconfirmed_results() {
        assert_eq!(
            onedrive_result(0, Some(WINGET_NO_APPLICATIONS_FOUND))
                .unwrap()
                .message,
            "OneDrive удалён."
        );
        assert!(onedrive_result(0, Some(0)).is_err());
        assert!(onedrive_result(0, Some(1)).is_err());
        assert!(onedrive_result(0, None).is_err());
        assert!(
            onedrive_result(0x800704C7, None)
                .unwrap()
                .message
                .contains("отменено")
        );
        assert!(
            onedrive_result(WINGET_NO_APPLICATIONS_FOUND, None)
                .unwrap_err()
                .contains("не обнаружил")
        );
    }

    #[test]
    fn reports_leftovers_only_after_confirmed_removal() {
        assert!(
            onedrive_result(0, Some(WINGET_NO_APPLICATIONS_FOUND))
                .unwrap()
                .verified
        );
        assert!(!onedrive_result(0x800704C7, None).unwrap().verified);
        assert!(appx_result(Component::Cortana, "removed").unwrap().verified);
        assert!(!appx_result(Component::Cortana, "absent").unwrap().verified);
    }

    #[test]
    fn elevated_results_require_verification_and_valid_account_identity() {
        assert!(valid_sid("S-1-5-21-12345-678-900-1001"));
        assert!(!valid_sid("S-1-5-21-'other'"));
        assert!(!valid_sid("S-1-"));
        assert!(elevated_result(Component::Cortana, 0).is_ok());
        assert!(elevated_result(Component::Cortana, 4).is_err());
        assert!(elevated_result(Component::OneDrive, 3).is_ok());
        for error in 10..=14 {
            assert!(elevated_result(Component::OneDrive, error).is_err());
        }
    }

    #[test]
    fn bundled_powershell_scripts_parse_without_running_them() {
        for script in [ONEDRIVE_ADMIN, CORTANA_ADMIN] {
            let script = script.replace("__SID__", "S-1-5-21-12345-678-900-1001");
            let quoted = script.replace('\'', "''");
            let parse = format!(
                "$t=$null;$e=$null;[void][System.Management.Automation.Language.Parser]::ParseInput('{quoted}',[ref]$t,[ref]$e);if($e){{$e|Out-String;exit 1}}"
            );
            assert!(powershell(&parse, Some(Duration::from_secs(30)), None).is_ok());
        }
    }

    #[test]
    fn cortana_script_targets_original_user_and_verifies_result() {
        let script = CORTANA_ADMIN.replace("__SID__", "S-1-5-21-12345-678-900-1001");
        let harness = r#"
            $global:installed = $true
            function Get-AppxPackage($User, $Name) {
                if ($User -ne 'S-1-5-21-12345-678-900-1001' -or $Name -ne 'Microsoft.549981C3F5F10') {
                    throw 'Unexpected lookup'
                }
                if ($global:installed) {
                    [pscustomobject]@{
                        PackageFamilyName = 'Microsoft.549981C3F5F10_8wekyb3d8bbwe'
                        PackageFullName = 'fixture-cortana'
                        NonRemovable = $false
                    }
                }
            }
            function Remove-AppxPackage($User, $Package, $ErrorAction) {
                if ($User -ne 'S-1-5-21-12345-678-900-1001' -or $Package -ne 'fixture-cortana') {
                    throw 'Unexpected removal'
                }
                $global:installed = $false
            }
        "#;
        let successful = format!("{harness}\n{script}");
        assert!(powershell(&successful, Some(Duration::from_secs(30)), None).is_ok());
        let unchanged =
            successful.replace("$global:installed = $false", "$global:installed = $true");
        let error = powershell(&unchanged, Some(Duration::from_secs(30)), None).unwrap_err();
        assert!(error.to_string().contains("Код 13"), "{error}");
    }

    #[test]
    fn cortana_reports_removed_absent_and_protected() {
        assert!(
            appx_result(Component::Cortana, "removed")
                .unwrap()
                .message
                .contains("удалено")
        );
        assert!(
            appx_result(Component::Cortana, "absent")
                .unwrap()
                .message
                .contains("отсутствует")
        );
        assert!(appx_result(Component::Cortana, "protected").is_err());
        assert!(appx_result(Component::Cortana, "unknown").is_err());
    }
}
