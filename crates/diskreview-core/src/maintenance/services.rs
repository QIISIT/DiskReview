use super::Mode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scenario {
    Home,
    NoFax,
    NoPrint,
    NoXbox,
    NoController,
    NoMaps,
    NoLocation,
    NoPhone,
    NoCellular,
    NoInsider,
    NoVr,
    NoHotspot,
    NoSharing,
    NoRdp,
    OnDemand,
    RareSearch,
    NoTouch,
}

impl Scenario {
    pub const ALL: &[Self] = &[
        Self::Home,
        Self::NoFax,
        Self::NoPrint,
        Self::NoXbox,
        Self::NoController,
        Self::NoMaps,
        Self::NoLocation,
        Self::NoPhone,
        Self::NoCellular,
        Self::NoInsider,
        Self::NoVr,
        Self::NoHotspot,
        Self::NoSharing,
        Self::NoRdp,
        Self::OnDemand,
        Self::RareSearch,
        Self::NoTouch,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Home => crate::i18n::text("Домашний ПК"),
            Self::NoFax => crate::i18n::text("Без факса"),
            Self::NoPrint => crate::i18n::text("Без принтеров и печати в PDF"),
            Self::NoXbox => crate::i18n::text("Без Xbox, Game Pass и Game Bar"),
            Self::NoController => crate::i18n::text("Без контроллеров и аксессуаров Xbox"),
            Self::NoMaps => crate::i18n::text("Без офлайн-карт"),
            Self::NoLocation => crate::i18n::text("Без определения местоположения"),
            Self::NoPhone => crate::i18n::text("Без «Связи с телефоном»"),
            Self::NoCellular => crate::i18n::text("Без мобильной связи"),
            Self::NoInsider => crate::i18n::text("Вне программы Windows Insider"),
            Self::NoVr => crate::i18n::text("Без гарнитуры VR или Mixed Reality"),
            Self::NoHotspot => crate::i18n::text("Без мобильной точки доступа"),
            Self::NoSharing => crate::i18n::text("Без общего доступа к Интернету"),
            Self::NoRdp => crate::i18n::text("Без входящего удалённого рабочего стола"),
            Self::OnDemand => crate::i18n::text("Запуск по требованию"),
            Self::RareSearch => crate::i18n::text("Поиск используется редко"),
            Self::NoTouch => crate::i18n::text("Настольный ПК без сенсора и пера"),
        }
    }
}

pub struct Recommendation {
    pub scenario: Scenario,
    pub target: Mode,
    pub purpose: &'static str,
    pub risk: &'static str,
    pub keep_when: &'static str,
}

impl Recommendation {
    pub fn detail(&self) -> String {
        localized_format!(
            "{}\nРиск — {}\nОставьте текущий режим, если {}",
            self.purpose,
            self.risk,
            self.keep_when
        )
    }
}

macro_rules! recommendations {
    ($( $name:ident / $key:literal / $scenario:ident / $target:ident => $purpose:literal, $risk:literal, $keep:literal; )+) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Service { $($name),+ }

        impl Service {
            pub const ALL: &[Self] = &[$(Self::$name),+];

            pub fn key(self) -> &'static str {
                match self { $(Self::$name => $key),+ }
            }

            pub fn recommendation(self) -> Recommendation {
                match self {
                    $(Self::$name => Recommendation {
                        scenario: Scenario::$scenario,
                        target: Mode::$target,
                        purpose: crate::i18n::text($purpose),
                        risk: crate::i18n::text($risk),
                        keep_when: crate::i18n::text($keep),
                    }),+
                }
            }
        }
    }
}

recommendations! {
    DiagTrack / "DiagTrack" / Home / Disabled =>
        "Собирает диагностические сведения Windows.", "диагностические отчёты и часть данных поддержки станут недоступны.", "диагностика нужна поддержке или организации.";
    DevicePush / "dmwappushservice" / Home / Disabled =>
        "Обрабатывает WAP push-сообщения и участвует в управлении устройством.", "пострадают синхронизация управления и push-диагностика.", "ПК управляется организацией или DiagTrack ещё включена.";
    RemoteRegistry / "RemoteRegistry" / Home / Disabled =>
        "Позволяет управлять реестром по сети.", "удалённые инвентаризация и администрирование могут перестать работать.", "они нужны администратору или программе поддержки.";
    RetailDemo / "RetailDemo" / Home / Disabled =>
        "Поддерживает демонстрационный режим Windows.", "режим демонстрации в магазине станет недоступен.", "ПК используется для демонстраций.";
    RemoteAccess / "RemoteAccess" / Home / Disabled =>
        "Обслуживает входящий доступ и маршрутизацию RRAS.", "ПК перестанет обслуживать маршрутизацию и входящие VPN через RRAS.", "ПК работает как маршрутизатор или VPN-сервер.";
    MediaSharing / "WMPNetworkSvc" / Home / Disabled =>
        "Публикует медиатеку Windows Media Player в сети.", "телевизоры и сетевые клиенты потеряют эту медиатеку.", "вы передаёте медиа через Windows Media Player или DLNA.";
    WorkFolders / "workfolderssvc" / Home / Disabled =>
        "Синхронизирует рабочие папки организации.", "изменения в рабочих папках перестанут синхронизироваться.", "вы используете Work Folders.";
    OfflineFiles / "CscService" / Home / Disabled =>
        "Поддерживает автономную работу с сетевыми файлами.", "сетевые файлы могут быть недоступны без подключения.", "вы пользуетесь автономными сетевыми папками или ещё синхронизируете изменения.";
    AllJoyn / "AJRouter" / Home / Disabled =>
        "Маршрутизирует сообщения AllJoyn.", "совместимые устройства и приложения могут потерять связь.", "в доме есть устройства или программы AllJoyn.";
    SharedPc / "shpamsvc" / Home / Disabled =>
        "Управляет профилями в режиме общего ПК.", "политики общего ПК могут перестать обслуживать профили.", "устройство настроено в режиме общего ПК.";
    TcpSharing / "NetTcpPortSharing" / Home / Disabled =>
        "Предоставляет общий TCP-порт приложениям WCF.", "программы с общим портом net.tcp могут перестать подключаться.", "вы используете приложения WCF с net.tcp.";
    Wallet / "WalletService" / Home / Disabled =>
        "Обслуживает компоненты Wallet.", "приложения с интеграцией Wallet могут потерять доступ к своим функциям.", "вы используете Wallet или совместимое приложение.";
    Fax / "Fax" / NoFax / Disabled =>
        "Отправляет и принимает факсы.", "отправка и приём факсов станут недоступны.", "к ПК подключён факс или нужно отправлять факсы через Windows.";
    Print / "Spooler" / NoPrint / Disabled =>
        "Управляет очередью печати.", "пропадёт печать на принтерах и Microsoft Print to PDF.", "вы печатаете на физический, сетевой или виртуальный принтер, включая PDF.";
    XboxAuth / "XblAuthManager" / NoXbox / Disabled =>
        "Выполняет вход в Xbox Live.", "игры и приложения могут потерять вход и сетевые функции.", "вы используете Xbox, Game Pass, Game Bar или игры с Xbox Live.";
    XboxSaves / "XblGameSave" / NoXbox / Disabled =>
        "Синхронизирует сохранения Xbox Live.", "облачные игровые сохранения могут перестать синхронизироваться.", "вы играете в игры Xbox или Game Pass либо используете Game Bar.";
    XboxNetwork / "XboxNetApiSvc" / NoXbox / Disabled =>
        "Поддерживает сетевые возможности Xbox Live.", "может перестать работать совместная игра и связь с Xbox Live.", "вы используете Xbox, Game Pass, Game Bar или сетевые игры Xbox.";
    XboxController / "XboxGipSvc" / NoController / Disabled =>
        "Обслуживает контроллеры и аксессуары Xbox.", "аксессуары или их настройки могут перестать работать.", "вы подключаете контроллер или другой аксессуар Xbox.";
    Maps / "MapsBroker" / NoMaps / Disabled =>
        "Предоставляет доступ к скачанным картам.", "офлайн-карты в приложениях могут стать недоступны.", "вам нужны скачанные карты.";
    Location / "lfsvc" / NoLocation / Disabled =>
        "Предоставляет местоположение и геозоны.", "приложения потеряют доступ к местоположению и геозонам.", "вы используете навигацию, поиск устройства или другие приложения с геолокацией.";
    Phone / "PhoneSvc" / NoPhone / Disabled =>
        "Поддерживает функции телефонии Windows.", "могут перестать работать звонки и интеграция с телефоном.", "вы используете «Связь с телефоном» или функции телефонии.";
    Sms / "SmsRouter" / NoCellular / Disabled =>
        "Маршрутизирует SMS для устройств мобильной связи.", "SMS через мобильный модем могут стать недоступны.", "вы пользуетесь мобильным модемом, eSIM или SMS в Windows.";
    Insider / "wisvc" / NoInsider / Disabled =>
        "Поддерживает участие в Windows Insider.", "выбор и обслуживание предварительных сборок могут стать недоступны.", "ПК участвует в Windows Insider или используется для тестирования сборок.";
    OpenXr / "MixedRealityOpenXRSvc" / NoVr / Disabled =>
        "Поддерживает Windows Mixed Reality OpenXR.", "приложения OpenXR могут потерять доступ к гарнитуре.", "вы используете VR или Mixed Reality.";
    Spectrum / "spectrum" / NoVr / Disabled =>
        "Предоставляет пространственные данные для Windows Mixed Reality.", "возможны сбои пространственного отслеживания и границ.", "вы используете VR или Mixed Reality.";
    Perception / "perceptionsimulation" / NoVr / Disabled =>
        "Имитирует датчики и восприятие для Mixed Reality.", "могут перестать работать симуляторы и тесты.", "вы используете гарнитуру или разрабатываете приложения Mixed Reality.";
    Hotspot / "icssvc" / NoHotspot / Disabled =>
        "Предоставляет мобильную точку доступа Windows.", "устройства потеряют подключение через точку доступа этого ПК.", "ПК раздаёт Интернет через мобильную точку доступа.";
    InternetSharing / "SharedAccess" / NoSharing / Disabled =>
        "Предоставляет общий доступ к Интернету через ПК.", "могут перестать работать маршрутизация и общий доступ, включая мобильную точку доступа.", "этот ПК делится подключением или программы зависят от ICS.";
    RemoteDesktop / "TermService" / NoRdp / Disabled =>
        "Обслуживает входящие подключения к удалённому рабочему столу.", "входящий RDP станет недоступен. Вы можете потерять удалённый доступ к ПК.", "вы подключены по RDP или кто-либо использует входящий RDP и удалённую поддержку.";
    ErrorReporting / "WerSvc" / OnDemand / Manual =>
        "Формирует отчёты об ошибках Windows и приложений.", "постоянный сбор отчётов может измениться.", "отчётность нужна диагностике, поддержке или политике организации.";
    DeliveryOptimization / "DoSvc" / OnDemand / Manual =>
        "Доставляет обновления Windows и Microsoft Store.", "фоновые загрузки и обмен могут замедлиться.", "вы зависите от фоновой доставки обновлений или централизованного кэша.";
    Ssdp / "SSDPSRV" / OnDemand / Manual =>
        "Обнаруживает устройства и службы SSDP.", "сетевые и мультимедийные устройства могут обнаруживаться позже.", "вы полагаетесь на постоянное обнаружение SSDP или UPnP.";
    Upnp / "upnphost" / OnDemand / Manual =>
        "Позволяет ПК размещать устройства UPnP.", "устройства UPnP могут стать доступны только по запросу.", "другие устройства постоянно обращаются к UPnP на этом ПК.";
    Search / "WSearch" / RareSearch / Manual =>
        "Индексирует файлы и данные приложений.", "поиск Windows и Outlook может замедлиться или показывать неполные результаты.", "вы часто ищете файлы, письма или используете приложения с индексом Windows.";
    Touch / "TabletInputService" / NoTouch / Manual =>
        "Обслуживает сенсорную клавиатуру и рукописный ввод.", "сенсорный ввод может стать доступен с задержкой.", "вы используете сенсорный экран, перо или экранную клавиатуру.";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_and_modes_match_review() {
        let mut names = std::collections::BTreeSet::new();
        let protected = [
            "RasMan",
            "RpcSs",
            "DcomLaunch",
            "LSM",
            "SamSs",
            "CryptSvc",
            "EventLog",
            "Schedule",
            "Power",
            "ProfSvc",
            "Dhcp",
            "Dnscache",
            "NlaSvc",
            "nsi",
            "Wcmsvc",
            "BFE",
            "WinDefend",
            "wscsvc",
            "SecurityHealthService",
            "mpssvc",
            "wuauserv",
            "UsoSvc",
            "WaaSMedicSvc",
            "bits",
            "TrustedInstaller",
            "Audiosrv",
            "AudioEndpointBuilder",
            "BDESVC",
            "sppsvc",
            "AppXSvc",
            "StateRepository",
            "ClipSVC",
            "SysMain",
            "WbioSrvc",
        ];
        let manual = [
            "WerSvc",
            "DoSvc",
            "SSDPSRV",
            "upnphost",
            "WSearch",
            "TabletInputService",
        ];
        for &service in Service::ALL {
            let key = service.key();
            assert!(key.bytes().all(|byte| byte.is_ascii_alphanumeric()));
            assert!(names.insert(key.to_ascii_lowercase()));
            assert!(
                !protected
                    .iter()
                    .any(|value| key.eq_ignore_ascii_case(value))
            );
            let item = service.recommendation();
            assert!(Scenario::ALL.contains(&item.scenario));
            assert!(
                !item.purpose.is_empty() && !item.risk.is_empty() && !item.keep_when.is_empty()
            );
            assert_eq!(
                item.target,
                if manual.contains(&key) {
                    Mode::Manual
                } else {
                    Mode::Disabled
                }
            );
        }
        assert_eq!(names.len(), 35);
    }
}
