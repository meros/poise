//! Where a panel shows the windows that are put away in the scratchpad, as it says with
//! `poise_put_away_marks`. A look lets a window go to its mark there and come out of it.

use poise_desktop::PutAwayMarks;
use poise_math::Rect;

use crate::CommandError;
use crate::command::WmCommand;
use crate::state::WmState;

/// The place of the next one, and those of the containers that are there, by their `con_id`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Marks {
    pub next: Rect,
    pub containers: Vec<(u64, Rect)>,
}

/// The words after `poise_put_away_marks`.
pub(crate) fn parse(words: &[&str]) -> Option<WmCommand> {
    let (output, rest) = words.split_first()?;
    let marks = if rest.is_empty() {
        None
    } else {
        let (next, rest) = rest.split_at_checked(4)?;
        let containers = rest.chunks(5).map(|mark| {
            let (con_id, place) = mark.split_first()?;
            Some((con_id.parse().ok()?, rect(place)?))
        });
        Some(Marks {
            next: rect(next)?,
            containers: containers.collect::<Option<_>>()?,
        })
    };
    Some(WmCommand::PutAwayMarks {
        output: (*output).to_owned(),
        marks,
    })
}

fn rect(words: &[&str]) -> Option<Rect> {
    let [x, y, w, h] = <[&str; 4]>::try_from(words).ok()?;
    let at = |word| poise_types::number(word, -65536.0, 65536.0);
    let long = |word| poise_types::number(word, 1.0, 65536.0);
    Some(Rect::new(at(x)?, at(y)?, long(w)?, long(h)?))
}

impl WmState {
    /// `poise_put_away_marks`: it says all of the output's marks each time.
    pub(crate) fn mark_put_away(
        &mut self,
        output: &str,
        marks: Option<Marks>,
    ) -> Result<(), CommandError> {
        let id = (self.outputs.values())
            .find(|o| o.name == output)
            .map(|o| o.id)
            .ok_or_else(|| CommandError::failed(format!("No output matches '{output}'.")))?;
        let outputs = &self.outputs;
        self.put_away_marks.retain(|o, _| outputs.contains_key(o));
        let Some(marks) = marks else {
            self.put_away_marks.remove(&id);
            return Ok(());
        };
        let mut windows = std::collections::BTreeMap::new();
        for (con_id, mark) in marks.containers {
            // One that closed since the panel looked has no mark any more.
            let Some(container) = self.container_by_con_id(con_id) else {
                continue;
            };
            for node in self.subtree(container) {
                if let Some(leaf) = self.containers.get(&node).and_then(|c| c.as_leaf()) {
                    windows.insert(leaf.window, mark);
                }
            }
        }
        let next = marks.next;
        self.put_away_marks
            .insert(id, PutAwayMarks { next, windows });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desk() -> WmState {
        let mut wm = WmState::new();
        wm.add_output("DP-1", Rect::new(0.0, 0.0, 1000.0, 600.0), 1.0);
        wm
    }

    #[test]
    fn a_panel_says_all_its_marks_each_time() {
        let mut wm = desk();
        let (one, _) = wm.open_window("one", "app");
        let (two, _) = wm.open_window("two", "app");
        let id = |wm: &WmState, w| wm.window_to_node[&w].raw();
        let (a, b) = (id(&wm, one), id(&wm, two));
        let ok = |wm: &mut WmState, line: &str| {
            let (events, results) = wm.run_commands(line);
            assert!(results.iter().all(Result::is_ok), "{line}: {results:?}");
            assert!(events.is_empty(), "nothing is drawn for it: {events:?}");
        };
        let said = |wm: &WmState| wm.put_away_marks.values().next().cloned();
        let at = |x| Rect::new(x, 570.0, 24.0, 24.0);
        ok(
            &mut wm,
            &format!("poise_put_away_marks DP-1 90 570 24 24 {a} 10 570 24 24 {b} 50 570 24 24"),
        );
        let marks = said(&wm).unwrap();
        assert_eq!((marks.of(one), marks.of(two)), (at(10.0), at(50.0)));
        // The first one is gone, and one that nobody has is no error.
        ok(
            &mut wm,
            &format!("poise_put_away_marks DP-1 50 570 24 24 {b} 10 570 24 24 999999 50 570 24 24"),
        );
        let marks = said(&wm).unwrap();
        assert_eq!((marks.of(one), marks.of(two)), (at(50.0), at(10.0)));
        ok(&mut wm, "poise_put_away_marks DP-1");
        assert_eq!(said(&wm), None);
    }

    #[test]
    fn what_is_no_place_is_refused() {
        let mut wm = desk();
        for bad in [
            "",
            "DP-1 1 2 3",
            "DP-1 1 2 0 4",
            "DP-1 1 2 3 4 5",
            "DP-1 1 2 3 4 x 1 2 3 4",
            "DP-1 nan 2 3 4",
            "DP-9 1 2 3 4",
        ] {
            let (_, results) = wm.run_commands(&format!("poise_put_away_marks {bad}"));
            assert!(results.iter().any(Result::is_err), "{bad}");
        }
        assert!(wm.put_away_marks.is_empty());
    }
}
