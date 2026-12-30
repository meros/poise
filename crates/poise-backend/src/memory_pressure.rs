//! How short the computer is of memory, as the kernel counts it.

/// How much of the last 10 s some program of the computer waited for memory, in percent.
pub(crate) fn memory_pressure() -> Option<f32> {
    parse_pressure(&std::fs::read_to_string("/proc/pressure/memory").ok()?)
}

fn parse_pressure(text: &str) -> Option<f32> {
    let some = text.lines().find_map(|l| l.strip_prefix("some "))?;
    some.split_whitespace()
        .find_map(|field| field.strip_prefix("avg10="))?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pressure_is_that_of_any_program_in_ten_seconds() {
        let text = "some avg10=12.34 avg60=1.00 avg300=0.10 total=123\n\
                    full avg10=5.00 avg60=0.50 avg300=0.00 total=45\n";
        assert_eq!(parse_pressure(text), Some(12.34));
        assert_eq!(parse_pressure(""), None);
    }
}
