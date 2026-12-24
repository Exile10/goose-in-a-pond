//! Whether the host's wall clock can be believed. A board with no working real-time clock starts
//! with the last time it saved, behind by as long as it was off, until a time server answers
//! (`docs/developer/jetson-power-loss-recovery.md`).

/// The kernel's answer to whether a time source disciplines the clock, the reading `timedatectl
/// show -p NTPSynchronized` reports; `None` when it cannot be read. The remote-access helper reads
/// the same (`native/pondnet/cmd/pondnet/clock_linux.go`), but runs only while remote access is on.
#[cfg(target_os = "linux")]
pub fn synchronized() -> Option<bool> {
    // SAFETY: `timex` is plain integers, for which all zeroes is a valid value. Its `modes` of 0
    // asks the kernel to change nothing, which needs no privilege, and the kernel writes only into
    // the struct it is handed.
    let (state, status) = unsafe {
        let mut timex: libc::timex = std::mem::zeroed();
        (libc::adjtimex(&mut timex), timex.status)
    };
    (state >= 0).then_some(state != libc::TIME_ERROR && status & libc::STA_UNSYNC == 0)
}

/// Only Linux answers without a privileged or platform-specific call.
#[cfg(not(target_os = "linux"))]
pub fn synchronized() -> Option<bool> {
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_linux_says_whether_the_clock_is_synchronised() {
        assert_eq!(super::synchronized().is_some(), cfg!(target_os = "linux"));
    }
}
