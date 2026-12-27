use super::{lock, Event, Live, Overlay, Shared, Show};
use kalino_voice::barge_in::{SpeechDecision, SpeechEvent, SpeechPolicy};
use serde_json::json;

pub(super) fn localized(zh: &'static str, en: &'static str) -> &'static str {
    if kalino_base::lang::current() == "zh" { zh } else { en }
}

impl Shared {
    pub(super) fn announce(&self, event: SpeechEvent) {
        if let SpeechDecision::SpeakBrief(text) = SpeechPolicy::default().decide(&event) {
            self.desktop.feedback(json!({"speech":text}));
        }
    }
}

#[derive(Default)]
pub(super) struct Feedback {
    started: Option<f64>,
    question: bool,
    progress: bool,
    attention: bool,
}

fn question(text: &str) -> bool {
    let t = text.trim().to_ascii_lowercase();
    t.ends_with(['?', '？']) || ["什么","怎么","为什么","多少","哪里","哪个","几点","吗","能否","如何","告诉我","读给我","念给我"]
        .iter().any(|s| t.contains(s))
        || ["what ", "when ", "where ", "why ", "how ", "who ", "tell me ", "read aloud "]
            .iter().any(|s| t.starts_with(s))
}

impl Feedback {
    pub(super) fn input(&mut self, ev: &Event, s: &Shared) {
        let text = match ev {
            Event::Typed(e) => &e.text,
            Event::Speech(e) if e.r#final => &e.text,
            Event::Control(c) if matches!(c.kind.as_str(), "cancel"|"stop"|"pause"|"halt") => {
                *self = Self::default();
                s.desktop.feedback(json!({"speech":null}));
                return;
            }
            _ => return,
        };
        *self = Self { started: Some(s.now()), question: question(text), ..Default::default() };
    }

    pub(super) fn show(&mut self, show: &Show, s: &Shared) {
        let confirmation = show.ask.as_ref().is_some_and(|a| a.is_object()) || show.status == Overlay::CHOOSING;
        if confirmation || matches!(show.status.as_str(), Overlay::STUCK | Overlay::OFFLINE) {
            if self.attention { return; }
            self.attention = true;
            s.announce(if confirmation {
                SpeechEvent::HumanInterventionRequired {
                    reason: localized("需要你确认，请看屏幕。","Please check the screen to confirm.").into()
                }
            } else {
                SpeechEvent::Blocked {
                    reason: localized("任务遇到阻碍，请查看提示。","The task is blocked. Please check the message.").into()
                }
            });
        }
    }

    pub(super) fn answer(&mut self, text: &str, s: &Shared) {
        if self.question && !self.attention && !text.trim().is_empty() {
            s.announce(SpeechEvent::UserQuestion { answer: text.into() });
            self.question = false;
        }
    }
}

impl Live {
    pub(super) fn update_feedback(&mut self) {
        let Some(start) = self.feedback.started else { return };
        let elapsed_ms = ((self.now() - start) * 1000.) as u64;
        let core = lock(&self.s.core);
        if super::ENDED.contains(&core.status.as_str()) {
            self.feedback.started = None;
            return;
        }
        if core.status != "working" || core.speaking || self.talking > 0 ||
            self.feedback.progress || self.feedback.attention ||
            elapsed_ms < SpeechPolicy::default().long_task_threshold_ms { return; }
        drop(core);
        self.feedback.progress = true;
        self.s.announce(SpeechEvent::LongTaskTimeout {
            summary: localized("还在处理，请稍等。","Still working on it.").into(), elapsed_ms
        });
    }
}
