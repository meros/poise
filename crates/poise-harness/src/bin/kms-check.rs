//! Whether the fake card of poise-kms, which its tests use, still does what the kernel's virtual card
//! does: `kms-check /dev/dri/card1`. It lights the screens, so it takes no card but vkms.
//! `dev/run-vkms.sh` runs it.

use std::process::ExitCode;

use poise_kms::fake::compare;

fn main() -> ExitCode {
    let Some(path) = std::env::args_os().nth(1) else {
        eprintln!("usage: kms-check <vkms card>");
        return ExitCode::from(2);
    };
    match compare::run(path.as_ref()) {
        Ok(differences) if differences.is_empty() => {
            println!("kms-check: the fake card does as the virtual one");
            ExitCode::SUCCESS
        }
        Ok(differences) => {
            for difference in differences {
                eprintln!("kms-check: {difference}");
            }
            ExitCode::FAILURE
        }
        Err(err) => {
            eprintln!("kms-check: {err}");
            ExitCode::FAILURE
        }
    }
}
