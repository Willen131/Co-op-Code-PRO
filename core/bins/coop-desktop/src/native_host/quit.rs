//! Native confirmation also works with the renderer suspended or closed to the tray.
use windows_sys::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_SETFOREGROUND, MB_YESNO, MessageBoxW,
};

#[derive(Default)]
pub(super) struct QuitGuard {
    checking: bool,
    pub(super) confirmed_pid: Option<u32>,
}

impl QuitGuard {
    pub(super) fn request(&mut self, wake: &tokio::sync::Notify) {
        if !self.checking {
            self.checking = true;
            wake.notify_one();
        }
    }

    pub(super) fn checked(&mut self, idle: bool, pid: u32, current_pid: u32) -> bool {
        self.checking = false;
        if pid != current_pid {
            super::request_host_quit();
            return false;
        }
        if idle {
            return true;
        }
        if !confirm() {
            return false;
        }
        self.confirmed_pid = Some(pid);
        true
    }
}

fn confirm() -> bool {
    let locale = crate::win32_dialogs::detect_system_locale().unwrap_or_default();
    let message = match locale.split('-').next() {
        Some("zh") => "退出将停止运行中和排队中的任务，并关闭所有终端。确定退出吗？",
        Some("de") => {
            "Beim Beenden werden laufende und wartende Aufgaben gestoppt und alle Terminals geschlossen. Beenden?"
        }
        Some("es") => {
            "Al salir se detendrán las tareas activas y en cola y se cerrarán todas las terminales. ¿Salir?"
        }
        Some("fr") => {
            "Quitter arrêtera les tâches en cours et en attente et fermera tous les terminaux. Quitter ?"
        }
        Some("ja") => {
            "終了すると実行中および待機中のタスクが停止し、すべてのターミナルが閉じます。終了しますか？"
        }
        Some("ko") => {
            "종료하면 실행 중이거나 대기 중인 작업이 중지되고 모든 터미널이 닫힙니다. 종료하시겠습니까?"
        }
        Some("pt") => {
            "Sair interromperá as tarefas em execução e na fila e fechará todos os terminais. Sair?"
        }
        Some("ru") => {
            "При выходе все текущие и ожидающие задачи остановятся, а терминалы закроются. Выйти?"
        }
        Some("sv") => {
            "Om du avslutar stoppas pågående och köade uppgifter och alla terminaler stängs. Avsluta?"
        }
        _ => {
            "Quitting will stop running and queued tasks and close all terminals. Quit Co-op Code?"
        }
    };
    let text: Vec<u16> = message.encode_utf16().chain([0]).collect();
    // SAFETY: the tray STA owns the modal loop. Both strings outlive the call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            windows_sys::w!("Co-op Code"),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_SETFOREGROUND,
        ) == IDYES
    }
}
