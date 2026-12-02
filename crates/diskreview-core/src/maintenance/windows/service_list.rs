use super::{Mode, Service, ServiceList, device_push_available, management, service_mode};
use crate::{
    maintenance::{ServiceBackup, ServiceInfo},
    state::State,
};
use std::{io, mem::size_of, ptr};
use windows::core::PCWSTR;
use windows_sys::Win32::Foundation::ERROR_MORE_DATA;
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, ENUM_SERVICE_STATUS_PROCESSW, EnumServicesStatusExW, OpenSCManagerW,
    SC_ENUM_PROCESS_INFO, SC_HANDLE, SC_MANAGER_ENUMERATE_SERVICE, SERVICE_CONTINUE_PENDING,
    SERVICE_PAUSE_PENDING, SERVICE_PAUSED, SERVICE_RUNNING, SERVICE_START_PENDING,
    SERVICE_STATE_ALL, SERVICE_STOP_PENDING, SERVICE_STOPPED, SERVICE_WIN32,
};

struct Manager(SC_HANDLE);

impl Drop for Manager {
    fn drop(&mut self) {
        unsafe { CloseServiceHandle(self.0) };
    }
}

pub(super) fn read() -> Result<ServiceList, String> {
    let manager =
        Manager(unsafe { OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_ENUMERATE_SERVICE) });
    if manager.0.is_null() {
        return Err(io::Error::last_os_error().to_string());
    }
    let state = State::open().ok();
    let notice = state.is_none().then(|| {
        crate::i18n::text("Профиль недоступен. Режимы запуска доступны для просмотра.").into()
    });
    let device_push_available = device_push_available();
    let mut rows = Vec::new();
    // The buffers from SCM contain both aligned records and their UTF-16 strings.
    let mut buffer = vec![
        ENUM_SERVICE_STATUS_PROCESSW::default();
        (256 * 1024) / size_of::<ENUM_SERVICE_STATUS_PROCESSW>()
    ];
    let mut resume = 0;
    loop {
        let before = resume;
        let mut needed = 0;
        let mut returned = 0;
        let complete = unsafe {
            EnumServicesStatusExW(
                manager.0,
                SC_ENUM_PROCESS_INFO,
                SERVICE_WIN32,
                SERVICE_STATE_ALL,
                buffer.as_mut_ptr().cast(),
                (buffer.len() * size_of::<ENUM_SERVICE_STATUS_PROCESSW>()) as u32,
                &mut needed,
                &mut returned,
                &mut resume,
                ptr::null(),
            )
        } != 0;
        if !complete {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_MORE_DATA as i32) || resume == before {
                return Err(error.to_string());
            }
        }
        for record in &buffer[..returned as usize] {
            let key = unsafe { PCWSTR(record.lpServiceName).to_string() }.unwrap_or_default();
            if key.is_empty() {
                continue;
            }
            let name = unsafe { PCWSTR(record.lpDisplayName).to_string() }
                .ok()
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| key.clone());
            let mode = service_mode(&key).ok().flatten();
            let changeable = Service::ALL
                .iter()
                .copied()
                .find(|service| key.eq_ignore_ascii_case(service.key()));
            let backup = state
                .as_ref()
                .zip(changeable)
                .map(|(state, service)| ServiceBackup::read(state, service));
            let can_apply = match (changeable, mode, backup.as_ref()) {
                (Some(service), Some(current), Some(Ok(backup))) => {
                    let target = service.recommendation().target;
                    current != Mode::Disabled
                        && current != target
                        && backup.is_none_or(|backup| {
                            backup.before == current && backup.applied == target
                        })
                        && (service != Service::DevicePush || device_push_available)
                }
                _ => false,
            };
            let saved = backup
                .and_then(Result::ok)
                .flatten()
                .filter(|backup| mode.is_some_and(|mode| backup.restore_from(mode)))
                .map(|backup| backup.before);
            rows.push(ServiceInfo {
                name,
                key,
                status: match record.ServiceStatusProcess.dwCurrentState {
                    SERVICE_RUNNING => crate::i18n::text("Работает"),
                    SERVICE_STOPPED => crate::i18n::text("Остановлена"),
                    SERVICE_START_PENDING | SERVICE_CONTINUE_PENDING => {
                        crate::i18n::text("Запускается")
                    }
                    SERVICE_STOP_PENDING => crate::i18n::text("Останавливается"),
                    SERVICE_PAUSED | SERVICE_PAUSE_PENDING => crate::i18n::text("Приостановлена"),
                    _ => crate::i18n::text("Состояние неизвестно"),
                },
                startup: mode.map_or(crate::i18n::text("Режим неизвестен"), Mode::label),
                changeable,
                can_apply,
                saved,
            });
        }
        if complete {
            break;
        }
    }
    rows.sort_by_cached_key(|row| {
        (
            row.changeable.is_none(),
            row.name.to_lowercase(),
            row.key.clone(),
        )
    });
    Ok(ServiceList {
        rows,
        notice,
        management_warning: Some(management::management_warning()),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn enumerates_print_spooler_as_a_regular_user() {
        let list = super::read().unwrap();
        assert!(list.rows.len() > 2);
        assert!(
            list.rows
                .iter()
                .any(|row| row.changeable == Some(super::Service::Print))
        );
    }
}
