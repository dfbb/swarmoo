use swarmoo_core::{Locale, i18n as core_i18n};

pub fn label(locale: Locale, key: &str) -> &'static str {
    let shared = core_i18n::t(locale, key);
    if !shared.is_empty() {
        return shared;
    }
    match (locale, key) {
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
        _ => "?",
    }
}
