use crate::ui::theme::ThemePalette;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppRoute {
    Home,
    Accounts,
    Keys,
    Proxy,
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
            Self::Tools => "tools",
            Self::Logs => "logs",
            Self::Settings => "settings",
            Self::About => "about",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Home => "主页",
            Self::Accounts => "账户管理",
            Self::Keys => "API Key 管理",
            Self::Proxy => "本地反代",
            Self::Tools => "常用工具",
            Self::Logs => "系统日志",
            Self::Settings => "设置",
            Self::About => "关于",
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

pub struct UiShared<'a> {
    pub palette: &'a ThemePalette,
    pub actions: &'a mut Vec<UiAction>,
}

impl<'a> UiShared<'a> {
    pub fn push(&mut self, action: UiAction) {
        self.actions.push(action);
    }
}
