use crate::ui::theme::ThemePalette;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppRoute {
    Home,
    Accounts,
    Keys,
    Proxy,
    Relay,
    Tools,
    Logs,
    Settings,
    About,
}

impl AppRoute {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "home" => Some(Self::Home),
            "accounts" => Some(Self::Accounts),
            "keys" => Some(Self::Keys),
            "proxy" => Some(Self::Proxy),
            "relay" => Some(Self::Relay),
            "tools" => Some(Self::Tools),
            "logs" => Some(Self::Logs),
            "settings" => Some(Self::Settings),
            "about" => Some(Self::About),
            _ => None,
        }
    }

    pub fn as_name(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Accounts => "accounts",
            Self::Keys => "keys",
            Self::Proxy => "proxy",
            Self::Relay => "relay",
            Self::Tools => "tools",
            Self::Logs => "logs",
            Self::Settings => "settings",
            Self::About => "about",
        }
    }

    pub fn title(self) -> String {
        match self {
            Self::Home => crate::i18n::t("app.navHome"),
            Self::Accounts => crate::i18n::t("app.navAccounts"),
            Self::Keys => crate::i18n::t("app.navKeys"),
            Self::Proxy => crate::i18n::t("app.navProxyLocal"),
            Self::Relay => crate::i18n::t("app.navProxyRelay"),
            Self::Tools => crate::i18n::t("app.navTools"),
            Self::Logs => crate::i18n::t("app.navLogs"),
            Self::Settings => crate::i18n::t("app.navSettings"),
            Self::About => crate::i18n::t("app.navAbout"),
        }
    }
}

#[derive(Debug, Clone)]
pub enum UiAction {
    Navigate(AppRoute),
    ApplyThemeSettings,
    OpenAccountModal(AccountModalRequest),
    OpenKeyModal(KeyModalRequest),
    OpenProxyModal(ProxyModalRequest),
    OpenRelayModal(RelayModalRequest),
    OpenUpdateModal,
    OpenRefreshLogs { scope: String },
    OpenRefreshDetail { log_id: String },
    HideToTray,
    RequestQuit,
}

#[derive(Debug, Clone)]
pub enum AccountModalRequest {
    Add,
    Edit(String),
    ImportFile,
    ImportText,
    Export(Vec<String>),
    Test(String),
    CreateApiKey(String),
    BatchCreateApiKey(Vec<String>),
    Subscription(String),
    BatchSubscription(Vec<String>),
    UsageHistory(String),
    BatchModels(Vec<String>),
    BatchNote(Vec<String>),
    BatchQuery(Vec<String>),
    GroupManage,
    GroupPicker(Vec<String>),
    ModelList(String),
    KiroToolsCheck,
}

#[derive(Debug, Clone)]
pub enum KeyModalRequest {
    Add,
    Import,
    Export(Vec<String>),
    Test(String),
    BatchTest(Vec<String>),
    BatchModels(Vec<String>),
    BatchNote(Vec<String>),
    GroupManage,
    GroupPicker(Vec<String>),
    UsageHistory(String),
    GatewayHistory,
    KiroCliConnect,
}

#[derive(Debug, Clone)]
pub enum ProxyModalRequest {
    Endpoints,
    Keys,
}

#[derive(Debug, Clone)]
pub enum RelayModalRequest {
    AddProvider,
    EditProvider(String),
    EditModels(String),
}

pub struct UiShared<'a> {
    pub palette: &'a ThemePalette,
    pub actions: &'a mut Vec<UiAction>,
}

impl<'a> UiShared<'a> {
    pub fn push(&mut self, action: UiAction) {
        self.actions.push(action);
    }
}
