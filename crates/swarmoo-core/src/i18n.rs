use crate::domain::{BotState, JrpgTheme, Locale};

pub fn t(locale: Locale, key: &str) -> &'static str {
    match (locale, key) {
        (Locale::En, "nav.projects") => "Projects",
        (Locale::Zh, "nav.projects") => "项目",
        (Locale::En, "nav.bots") => "Bots",
        (Locale::Zh, "nav.bots") => "机器人",
        (Locale::En, "nav.chat") => "Chat",
        (Locale::Zh, "nav.chat") => "对话",
        (Locale::En, "nav.inbox") => "Inbox",
        (Locale::Zh, "nav.inbox") => "收件箱",
        (Locale::En, "nav.kanban") => "Kanban",
        (Locale::Zh, "nav.kanban") => "看板",
        (Locale::En, "nav.prompts") => "Prompts",
        (Locale::Zh, "nav.prompts") => "提示词",
        (Locale::En, "nav.quota") => "Quota",
        (Locale::Zh, "nav.quota") => "额度",
        (Locale::En, "nav.remote") => "Remote",
        (Locale::Zh, "nav.remote") => "远程",
        (Locale::En, "nav.settings") => "Settings",
        (Locale::Zh, "nav.settings") => "设置",
        (Locale::En, "action.approve") => "Approve",
        (Locale::Zh, "action.approve") => "批准",
        (Locale::En, "action.reject") => "Reject",
        (Locale::Zh, "action.reject") => "驳回",
        (Locale::En, "action.stop") => "Stop",
        (Locale::Zh, "action.stop") => "停止",
        (Locale::En, "action.send") => "Send",
        (Locale::Zh, "action.send") => "发送",
        (Locale::En, "action.reset") => "Reset",
        (Locale::Zh, "action.reset") => "重置",
        (Locale::En, "action.export") => "Export",
        (Locale::Zh, "action.export") => "导出",
        (Locale::En, "action.import") => "Import",
        (Locale::Zh, "action.import") => "导入",
        (Locale::En, "action.rollback") => "Rollback",
        (Locale::Zh, "action.rollback") => "回滚",
        _ => "",
    }
}

pub fn bot_state_label(locale: Locale, state: BotState) -> &'static str {
    match (locale, state) {
        (Locale::En, BotState::Idle) => "Idle",
        (Locale::Zh, BotState::Idle) => "空闲",
        (Locale::En, BotState::Thinking) => "Thinking",
        (Locale::Zh, BotState::Thinking) => "思考中",
        (Locale::En, BotState::Coding) => "Coding",
        (Locale::Zh, BotState::Coding) => "编码中",
        (Locale::En, BotState::Running) => "Running",
        (Locale::Zh, BotState::Running) => "运行中",
        (Locale::En, BotState::Communicating) => "Communicating",
        (Locale::Zh, BotState::Communicating) => "协作中",
        (Locale::En, BotState::Reviewing) => "Reviewing",
        (Locale::Zh, BotState::Reviewing) => "审校中",
        (Locale::En, BotState::WaitingHuman) => "Waiting Human",
        (Locale::Zh, BotState::WaitingHuman) => "等待人类",
        (Locale::En, BotState::Done) => "Done",
        (Locale::Zh, BotState::Done) => "已完成",
        (Locale::En, BotState::Error) => "Error",
        (Locale::Zh, BotState::Error) => "异常",
        (Locale::En, BotState::Sleeping) => "Sleeping",
        (Locale::Zh, BotState::Sleeping) => "休眠",
    }
}

pub fn theme_label(locale: Locale, theme: JrpgTheme) -> &'static str {
    match (locale, theme) {
        (Locale::En, JrpgTheme::HeroesDemonLord) => "Heroes vs. Demon Lord",
        (Locale::Zh, JrpgTheme::HeroesDemonLord) => "勇者打魔王",
        (Locale::En, JrpgTheme::Office) => "Office Simulator",
        (Locale::Zh, JrpgTheme::Office) => "办公室模拟",
        (Locale::En, JrpgTheme::Classroom) => "Classroom",
        (Locale::Zh, JrpgTheme::Classroom) => "上课教室",
    }
}

pub fn nickname_pool(locale: Locale) -> &'static [&'static str] {
    match locale {
        Locale::Zh => &["大超", "小美", "阿狗", "老王", "小琳", "铁柱", "豆豆", "阿杰"],
        Locale::En => &["Bob", "Alice", "Allen", "Clara", "Max", "Nora", "Sam", "Tess"],
    }
}
