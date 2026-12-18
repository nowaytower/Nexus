#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
  #[cfg(desktop)]
  {
    if let Ok(exe) = std::env::current_exe() {
      if let Some(dir) = exe.parent() {
        let marker = dir.join("portable.txt").is_file() || dir.join("portable").is_file() || dir.join("data-dir.txt").is_file();
        if marker {
          let log_path = dir.join("portable-boot.log");
          let log_line = |msg: &str| {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&log_path) {
              let _ = writeln!(f, "[{}] {}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0), msg);
            }
          };
          log_line("main start");
          let log_path2 = log_path.clone();
          std::panic::set_hook(Box::new(move |info| {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&log_path2) {
              let _ = writeln!(f, "[panic] {}", info);
            }
          }));
          multi_agent_account_manager_lib::run();
          log_line("run returned");
          return;
        }
      }
    }
  }
  multi_agent_account_manager_lib::run();
}
