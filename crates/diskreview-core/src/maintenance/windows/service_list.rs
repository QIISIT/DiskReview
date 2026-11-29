use super::{Mode, Service, ServiceList, service_mode};
use crate::{maintenance::ServiceInfo, state::State};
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
    let notice = state
        .is_none()
        .then(|| "Профиль недоступен. Режимы запуска доступны для просмотра.".into());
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
                .into_iter()
                .find(|service| key.eq_ignore_ascii_case(service.key()));
            let saved = match (state.as_ref(), changeable) {
                (Some(state), Some(service)) => state
                    .preference(&format!("service.{}", service.key()))
                    .ok()
                    .flatten()
                    .as_deref()
                    .and_then(Mode::from_arg),
                _ => None,
            };
            rows.push(ServiceInfo {
                name,
                key,
                status: match record.ServiceStatusProcess.dwCurrentState {
                    SERVICE_RUNNING => "Работает",
                    SERVICE_STOPPED => "Остановлена",
                    SERVICE_START_PENDING | SERVICE_CONTINUE_PENDING => "Запускается",
                    SERVICE_STOP_PENDING => "Останавливается",
                    SERVICE_PAUSED | SERVICE_PAUSE_PENDING => "Приостановлена",
                    _ => "Состояние неизвестно",
                },
                startup: mode.map_or("Режим неизвестен", Mode::label),
                changeable,
                can_disable: state.is_some() && mode.is_some_and(|mode| mode != Mode::Disabled),
                saved: saved.filter(|_| mode.is_some()),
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
    Ok(ServiceList { rows, notice })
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
