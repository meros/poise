//! A program that Poise started leaves nothing in the process list when it ends.

use std::path::Path;
use std::time::Duration;

use poise_harness::HeadlessCompositor;
use poise_harness::wait;

#[test]
fn a_started_program_is_gone_when_it_ends() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (pid, end) = (dir.path().join("pid"), dir.path().join("end"));
    let compositor = HeadlessCompositor::start(640, 480);
    // A file, since a `;` ends a command.
    let program = dir.path().join("program");
    let text = format!(
        "echo $$ > {0}.tmp\nmv {0}.tmp {0}\nwhile [ ! -e {1} ]; do sleep 0.02; done\n",
        pid.display(),
        end.display()
    );
    std::fs::write(&program, text).expect("program");
    compositor.run_command(&format!("exec exec sh {}", program.display()));
    let until = |what: &str, done: &dyn Fn() -> bool| {
        let mut patience = wait::Patience::new();
        while !done() {
            assert!(!patience.exhausted(), "{what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    until("the program never ran", &|| pid.exists());
    let pid = std::fs::read_to_string(&pid).expect("pid");
    let process = Path::new("/proc").join(pid.trim());
    assert!(process.exists());
    std::fs::write(&end, "").expect("end");
    until("the program ended and is still listed", &|| {
        !process.exists()
    });
}
