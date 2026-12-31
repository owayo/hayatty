//! Whether a trial ran under the conditions it is supposed to have. A trial that did not is
//! kept with its reasons, because its times look like those of a slower version.
use serde_json::{Value, json};

/// The limit for the share of the whole machine that other processes may use.
pub(super) const BUSY_PERCENT: f64 = 8.;

/// Follows the focus from the first paint until the last timed section. A change of focus
/// repaints the window, so nothing has to watch for it.
#[derive(Default)]
pub(super) struct Focus {
    focused: bool,
    lost: bool,
    absent: bool,
}

impl Focus {
    pub fn painted(&mut self, focused: bool) {
        self.lost |= self.focused && !focused && !self.absent;
        self.focused = focused;
    }

    /// The timed sections start. The app assumes the focus until it hears otherwise, so a
    /// window that never came to the front only shows in what the system says.
    pub fn begin(&mut self, in_front: bool) {
        self.focused &= in_front;
        self.absent = !self.focused;
        // The start behind another window already covers that.
        self.lost &= self.focused;
    }

    /// Between two sections. A window that is covered may not repaint.
    pub fn check(&mut self, in_front: bool) {
        self.painted(self.focused && in_front);
    }
}

/// The highest load by other processes in any section of the report.
fn busiest(report: &Value) -> f64 {
    match report {
        Value::Object(sections) => sections
            .iter()
            .map(|(key, value)| match key.as_str() {
                "other_cpu_percent" => value.as_f64().unwrap_or(0.),
                _ => busiest(value),
            })
            .fold(0., f64::max),
        Value::Array(sections) => sections.iter().map(busiest).fold(0., f64::max),
        _ => 0.,
    }
}

/// `None` stands for a trial that gave up. It leaves only the reasons.
pub(super) fn judge(report: Option<Value>, focus: &Focus) -> Value {
    let incomplete = report.is_none();
    let mut report = report.unwrap_or_else(|| json!({"schema": 1}));
    let reasons: Vec<_> = [
        (focus.absent, "not_focused"),
        (focus.lost, "focus_lost"),
        (busiest(&report) > BUSY_PERCENT, "busy"),
        (incomplete, "incomplete"),
    ]
    .into_iter()
    .filter_map(|(found, reason)| found.then_some(reason))
    .collect();
    report["valid"] = json!(reasons.is_empty());
    report["reasons"] = json!(reasons);
    report
}

/// Whether the trial or one of the clips gave up.
pub(super) fn incomplete(report: &Value) -> bool {
    let gave_up = |report: &Value| {
        let reasons = report["reasons"].as_array();
        reasons.is_some_and(|reasons| reasons.iter().any(|reason| reason == "incomplete"))
    };
    gave_up(report)
        || report
            .as_object()
            .is_some_and(|report| report.values().any(gave_up))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn focus(run: impl FnOnce(&mut Focus)) -> Value {
        let mut focus = Focus::default();
        run(&mut focus);
        judge(Some(json!({})), &focus)["reasons"].clone()
    }

    #[test]
    fn a_window_that_stays_in_front_is_valid() {
        let reasons = focus(|f| {
            // The system may activate the app only after its first paint.
            f.painted(false);
            f.painted(true);
            f.begin(true);
            f.painted(true);
            f.check(true);
        });
        assert_eq!(reasons, json!([]));
    }

    #[test]
    fn starting_behind_another_window_is_not_a_loss_of_focus() {
        // The app takes the focus for granted until the system tells it otherwise.
        for believed in [true, false] {
            let reasons = focus(|f| {
                f.painted(true);
                f.painted(believed);
                f.begin(false);
                f.painted(believed);
                f.check(false);
            });
            assert_eq!(reasons, json!(["not_focused"]), "{believed}");
        }
    }

    #[test]
    fn a_loss_of_focus_stays_recorded_after_the_window_returns() {
        for painted in [true, false] {
            let reasons = focus(|f| {
                f.painted(true);
                f.begin(true);
                if painted {
                    f.painted(false);
                } else {
                    f.check(false);
                }
                f.painted(true);
                f.check(true);
            });
            assert_eq!(reasons, json!(["focus_lost"]), "{painted}");
        }
    }

    #[test]
    fn any_section_above_the_limit_makes_the_trial_busy() {
        let judged = |load: Value| {
            let mut focus = Focus::default();
            focus.painted(true);
            focus.begin(true);
            let report = json!({
                "typing": {"other_cpu_percent": 1.5},
                "runs": [{"typing": {"other_cpu_percent": load}}],
                "cpu_percent": 90,
            });
            judge(Some(report), &focus)
        };
        for quiet in [json!(BUSY_PERCENT), Value::Null] {
            let report = judged(quiet);
            assert_eq!(
                (&report["valid"], &report["reasons"]),
                (&json!(true), &json!([]))
            );
        }
        let report = judged(json!(8.1));
        assert_eq!(report["valid"], false);
        assert_eq!(report["reasons"], json!(["busy"]));
        assert_eq!(report["cpu_percent"], 90);
    }

    #[test]
    fn a_trial_that_gave_up_leaves_its_reasons() {
        let mut focus = Focus::default();
        focus.painted(true);
        focus.begin(true);
        focus.painted(false);
        let report = judge(None, &focus);
        assert_eq!(report["reasons"], json!(["focus_lost", "incomplete"]));
        assert!(incomplete(&report));
        assert!(incomplete(
            &json!({"valid": true, "reasons": [], "video": report})
        ));
        assert!(!incomplete(&judge(Some(json!({"video": {}})), &focus)));
    }
}
