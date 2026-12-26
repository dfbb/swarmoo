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
        (Locale::En, "app.title") => "Swarmoo",
        (Locale::Zh, "app.title") => "Swarmoo",
        (Locale::En, "status.keep_daemon") => "Daemon stays resident on window close",
        (Locale::Zh, "status.keep_daemon") => "关闭窗口后后台 Daemon 保持常驻",
        (Locale::En, "status.stop_daemon") => "Stop Daemon & Quit",
        (Locale::Zh, "status.stop_daemon") => "停止后台并退出",
        (Locale::En, "status.refresh") => "Refresh",
        (Locale::Zh, "status.refresh") => "刷新",
        (Locale::En, "action.resolve") => "Resolve",
        (Locale::Zh, "action.resolve") => "已处理",
        (Locale::En, "action.save") => "Save",
        (Locale::Zh, "action.save") => "保存",
        (Locale::En, "action.create") => "Create",
        (Locale::Zh, "action.create") => "创建",
        (Locale::En, "action.spawn") => "Spawn Bot",
        (Locale::Zh, "action.spawn") => "启动 Bot",
        (Locale::En, "action.teardown") => "Teardown",
        (Locale::Zh, "action.teardown") => "销毁",
        (Locale::En, "action.probe") => "Probe Quota",
        (Locale::Zh, "action.probe") => "探测额度",
        (Locale::En, "action.sleepytoken_tick") => "Run Sleepytoken Tick",
        (Locale::Zh, "action.sleepytoken_tick") => "触发夜间任务",
        (Locale::En, "action.ctrl_c") => "Ctrl+C",
        (Locale::Zh, "action.ctrl_c") => "Ctrl+C 中断",
        (Locale::En, "action.browse") => "Browse...",
        (Locale::Zh, "action.browse") => "浏览...",
        (Locale::En, "inbox.folded") => "Folded low-signal items",
        (Locale::Zh, "inbox.folded") => "已折叠低优内部消息",
        (Locale::En, "remote.enable") => "Enable Remote Access",
        (Locale::Zh, "remote.enable") => "开启远程访问",
        (Locale::En, "remote.disable") => "Disable Remote Access",
        (Locale::Zh, "remote.disable") => "关闭远程访问",
        (Locale::En, "settings.keep_resident") => "Keep Daemon resident when closing GUI",
        (Locale::Zh, "settings.keep_resident") => "关闭 GUI 时保持 Daemon 常驻",
        (Locale::En, "lang.toggle") => "中文",
        (Locale::Zh, "lang.toggle") => "EN",
        (Locale::En, "tui.no_bots") => "No bots running",
        (Locale::Zh, "tui.no_bots") => "暂无运行中的机器人",
        (Locale::En, "tui.footer") => {
            " Alt+←/→ Switch | Alt+1-9 Jump | Ctrl+C Interrupt | Alt+L EN/中文 | Ctrl+Q Quit"
        }
        (Locale::Zh, "tui.footer") => {
            " Alt+←/→ 切换 | Alt+1-9 跳转 | Ctrl+C 中断 | Alt+L EN/中文 | Ctrl+Q 退出"
        }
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
