//! Small helpers shared by every layer. This module depends on no other module.
use std::sync::{Mutex, MutexGuard, PoisonError};

/// A worker that panicked must not take the UI down through a poisoned lock.
pub fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn size(n: u64) -> String {
    if n < 1024 {
        n.to_string()
    } else if n < 1024 * 1024 {
        format!("{:.1}K", n as f64 / 1024.0)
    } else if n < 1024 * 1024 * 1024 {
        format!("{:.1}M", n as f64 / 1048576.0)
    } else {
        format!("{:.1}G", n as f64 / 1073741824.0)
    }
}

pub fn wildcard(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    let mut dp = vec![false; n.len() + 1];
    dp[0] = true;
    for c in p {
        let mut next = vec![false; n.len() + 1];
        if c == '*' {
            next[0] = dp[0];
        }
        for j in 1..=n.len() {
            next[j] = if c == '*' {
                dp[j] || next[j - 1]
            } else {
                dp[j - 1] && (c == '?' || c == n[j - 1])
            };
        }
        dp = next;
    }
    dp[n.len()]
}
