//! `ends-with-parent <program> [args...]`: runs a program that the kernel kills when its parent
//! ends, as `bwrap --die-with-parent` does.

use std::os::unix::process::CommandExt;

fn main() {
    let mut args = std::env::args_os().skip(1);
    let program = args.next().expect("a program");
    // SAFETY: takes plain values.
    let set = unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) };
    assert_eq!(set, 0, "prctl");
    panic!("{}", std::process::Command::new(program).args(args).exec());
}
