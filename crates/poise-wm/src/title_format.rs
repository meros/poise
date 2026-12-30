//! What a `title_format` says about a window: sway's `parse_title_format`.

use std::sync::OnceLock;

use regex::Regex;

use crate::tree::WindowMeta;

/// The placeholders of sway that Poise has nothing to put in for.
pub(crate) const SANDBOX: [&str; 3] =
    ["%sandbox_engine", "%sandbox_app_id", "%sandbox_instance_id"];

/// The tags of Pango. Sway reads them when the font starts with `pango:`; Poise draws a title in
/// one style (`poise_style title`) and leaves them out.
fn tags() -> Option<&'static Regex> {
    static TAGS: OnceLock<Option<Regex>> = OnceLock::new();
    let tags = || Regex::new(r"</?(?:b|big|i|s|span|sub|sup|small|tt|u)(?:\s[^<>]*)?/?>").ok();
    TAGS.get_or_init(tags).as_ref()
}

pub(crate) fn has_markup(format: &str) -> bool {
    tags().is_some_and(|tags| tags.is_match(format))
}

/// `format`, as the user wrote it, without its markup. Nothing that an app says comes here.
pub(crate) fn without_markup(format: &str) -> String {
    if !has_markup(format) {
        return format.to_string();
    }
    let text = tags().map_or(format.into(), |tags| tags.replace_all(format, ""));
    // `&amp;` last, so that `&amp;lt;` is `&lt;`.
    let marks = [
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&apos;", "'"),
        ("&amp;", "&"),
    ];
    marks
        .iter()
        .fold(text.into_owned(), |text, (from, to)| text.replace(from, to))
}

impl WindowMeta {
    /// The text that the `title_format` of the window makes, if it has one. What the app says is
    /// put in as it is: neither a placeholder nor markup in it means anything.
    #[must_use]
    pub fn formatted_title(&self) -> Option<String> {
        let mut rest = self.title_format.as_deref()?;
        let class = self.x11_class().unwrap_or_default();
        let values = [
            ("%title", self.title.as_str()),
            ("%app_id", self.wayland_app_id().unwrap_or_default()),
            ("%class", class),
            // xwayland-satellite tells only the class, which `get_tree` gives for both too.
            ("%instance", class),
            ("%shell", self.shell.sway_name()),
        ];
        let values = values.into_iter().chain(SANDBOX.map(|name| (name, "")));
        let mut text = String::new();
        while let Some(at) = rest.find('%') {
            text.push_str(&rest[..at]);
            rest = &rest[at..];
            let known = values.clone().find(|(name, _)| rest.starts_with(name));
            // Any other `%` stands for itself.
            let (name, value) = known.unwrap_or(("%", "%"));
            text.push_str(value);
            rest = &rest[name.len()..];
        }
        text.push_str(rest);
        Some(text)
    }
}

#[cfg(test)]
mod tests {
    use crate::state::{WmEvent, WmState};
    use crate::tree::WindowShell;
    use poise_types::WindowId;

    fn desk() -> WmState {
        let mut wm = WmState::new();
        wm.add_output("O", poise_math::Rect::new(0.0, 0.0, 800.0, 600.0), 1.0);
        wm
    }

    fn shown(wm: &WmState, window: WindowId) -> String {
        wm.container_tab_label(wm.window_to_node[&window]).0
    }

    fn format(wm: &mut WmState, format: &str) {
        let results = wm.run_commands(&format!("title_format {format}")).1;
        assert_eq!(results, [Ok(())], "{format}");
    }

    #[test]
    fn placeholders_are_filled_in() {
        let mut wm = desk();
        let (window, _) = wm.open_window("Inbox", "mail");
        for (written, text) in [
            ("\"%app_id: %title\"", "mail: Inbox"),
            ("\"%title%title\"", "InboxInbox"),
            ("%title  -  %shell", "Inbox - xdg_shell"),
            // As in sway: nothing for what the window does not have.
            (
                "\"[%class|%instance|%sandbox_engine] %title\"",
                "[||] Inbox",
            ),
            // As in sway: what is no placeholder stays, also when it looks like the start of one.
            ("\"100% %titles %nope %\"", "100% Inboxs %nope %"),
            ("\"🎵 Spotify\"", "🎵 Spotify"),
            ("\"%é%title\"", "%éInbox"),
            ("%title", "Inbox"),
        ] {
            format(&mut wm, written);
            assert_eq!(shown(&wm, window), text, "{written}");
        }
        assert_eq!(
            wm.containers[&wm.window_to_node[&window]]
                .as_leaf()
                .unwrap()
                .title_format,
            None
        );
    }

    #[test]
    fn an_x11_window_has_a_class_and_no_app_id() {
        let mut wm = desk();
        let (window, _) = wm.open_window("Library", "Steam");
        wm.set_window_shell(window, WindowShell::Xwayland);
        format(&mut wm, "\"%shell %class %instance (%app_id) %title\"");
        assert_eq!(shown(&wm, window), "xwayland Steam Steam () Library");
    }

    #[test]
    fn the_title_follows_the_app() {
        let mut wm = desk();
        wm.run_commands("for_window [app_id=\"mail\"] title_format \"%app_id: %title\"");
        let (window, _) = wm.open_window("Inbox", "mail");
        assert_eq!(shown(&wm, window), "mail: Inbox");
        wm.update_window_metadata(window, Some("Drafts".into()), None);
        assert_eq!(shown(&wm, window), "mail: Drafts");
        wm.update_window_metadata(window, None, Some("post".into()));
        assert_eq!(shown(&wm, window), "post: Drafts");
    }

    /// An app chooses its title, so nothing in it may mean anything.
    #[test]
    fn what_an_app_says_is_text() {
        let mut wm = desk();
        let title = "<b>%app_id</b> &lt; %title";
        let (window, _) = wm.open_window(title, "<i>mail</i>");
        for written in ["\"%title (%app_id)\"", "\"<b>%title</b> (%app_id)\""] {
            format(&mut wm, written);
            assert_eq!(
                shown(&wm, window),
                format!("{title} (<i>mail</i>)"),
                "{written}"
            );
        }
    }

    #[test]
    fn markup_in_the_format_is_left_out_with_a_warning() {
        let mut wm = desk();
        let (window, _) = wm.open_window("Inbox", "mail");
        for (written, text) in [
            ("\"<b>%title</b> (%app_id)\"", "Inbox (mail)"),
            (
                "\"<span color='#ff0000' weight='bold'>&lt;X&gt;</span> %title\"",
                "<X> Inbox",
            ),
            ("\"<b>%title</b>\"", "Inbox"),
        ] {
            let outcome = wm
                .run_commands_told(&format!("title_format {written}"))
                .1
                .remove(0);
            assert_eq!(outcome.result, Ok(()));
            let warning = outcome.warning.expect(written);
            assert!(warning.contains("markup"), "{warning}");
            assert_eq!(shown(&wm, window), text, "{written}");
        }
        // Not markup, so all of it is text.
        for written in [
            "\"<%title>\"",
            "\"a <- %title &amp; b\"",
            "\"<bold>%title\"",
        ] {
            let outcome = wm
                .run_commands_told(&format!("title_format {written}"))
                .1
                .remove(0);
            assert_eq!(outcome.warning, None, "{written}");
        }
        assert_eq!(shown(&wm, window), "<bold>Inbox");
    }

    /// As sway's `view_update_title`.
    #[test]
    fn the_command_says_that_the_title_changed() {
        let mut wm = desk();
        let (window, _) = wm.open_window("Inbox", "mail");
        let events = wm.run_commands("title_format \"[%title]\"").0;
        assert!(
            events.contains(&WmEvent::WindowTitleChanged { window }),
            "{events:?}"
        );
        assert!(wm.run_commands("title_format").1[0].is_err());
    }
}
