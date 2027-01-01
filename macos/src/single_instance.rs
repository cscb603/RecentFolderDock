//! 单实例锁：`~/Library/Application Support/RecentFolderDock/instance.lock`（flock）。
//! CLI 命令不占锁；只有 GUI 常驻进程持有。

use fs2::FileExt;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

pub struct InstanceLock {
    file: File,
}

impl InstanceLock {
    /// 尝试获取锁。失败时返回已持有者 pid（读不到则 0）。
    pub fn acquire(path: &Path) -> Result<InstanceLock, i32> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut file = match OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)
        {
            Ok(f) => f,
            Err(_) => return Err(0),
        };
        match FileExt::try_lock_exclusive(&file) {
            Ok(_) => {
                let _ = file.set_len(0);
                let _ = file.seek(SeekFrom::Start(0));
                let _ = write!(file, "{}", std::process::id());
                let _ = file.flush();
                Ok(InstanceLock { file })
            }
            Err(_) => {
                let mut s = String::new();
                let _ = file.read_to_string(&mut s);
                Err(s.trim().parse::<i32>().unwrap_or(0))
            }
        }
    }

    /// 当前是否被别的进程占用；返回持锁者 pid（0 表示未占用或读不到）。
    pub fn holder_pid(path: &Path) -> i32 {
        if !path.exists() {
            return 0;
        }
        let Ok(mut f) = OpenOptions::new().read(true).open(path) else {
            return 0;
        };
        match FileExt::try_lock_exclusive(&f) {
            Ok(_) => {
                // 我们能拿到锁 → 没人持有；立即释放
                let _ = FileExt::unlock(&f);
                0
            }
            Err(_) => {
                let mut s = String::new();
                let _ = f.read_to_string(&mut s);
                s.trim().parse::<i32>().unwrap_or(-1)
            }
        }
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.file);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusive_lock() {
        let dir = std::env::temp_dir().join(format!("rfd-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("instance.lock");
        let l = InstanceLock::acquire(&p).unwrap();
        assert_eq!(InstanceLock::holder_pid(&p), std::process::id() as i32);
        // 同进程再次 acquire 也应失败（flock 是按打开文件描述）
        let second = InstanceLock::acquire(&p);
        assert!(second.is_err());
        drop(l);
        assert_eq!(InstanceLock::holder_pid(&p), 0);
        let l2 = InstanceLock::acquire(&p).unwrap();
        drop(l2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
