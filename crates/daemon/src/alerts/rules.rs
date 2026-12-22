//! What becomes a message, and when. Plain rules: no model, no I/O and no clock of its own.

use std::{collections::VecDeque, time::Duration};
use tokio::time::Instant;

const HOUR: Duration = Duration::from_secs(3600);
/// Messages in one hour, at most. What comes then waits and goes out together.
const PER_HOUR: usize = 10;
/// Lines in one message, at most.
const LINES: usize = 10;

/// Newer news about the same thing replace the older ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum About {
    /// A project and the question's id.
    Question(i64, String),
    Task(i64, u32),
    Answer(i64),
    /// An agent and a window of its plan, which all projects share. Empty: not known which.
    Limit(String),
}

struct News {
    about: About,
    project: i64,
    line: String,
    due: Instant,
    /// How often it was tried in vain.
    tries: usize,
    /// Part of the message that is on its way.
    out: bool,
}

#[derive(Debug, PartialEq)]
pub struct Message {
    /// Where the first line comes from.
    pub project: i64,
    pub lines: Vec<String>,
    /// Lines that did not fit.
    pub more: usize,
}

pub struct Rules {
    /// Nobody may have reacted for this long.
    wait: Duration,
    /// Before a message is tried again.
    pauses: [Duration; 3],
    news: Vec<News>,
    /// When the last messages went out.
    sent: VecDeque<Instant>,
}

impl Rules {
    pub fn new(wait: Duration) -> Self {
        // Who wants to know at once does not have a better network.
        let unit = if wait.is_zero() { Duration::from_secs(120) } else { wait };
        let pauses = [unit / 4, unit, unit * 4];
        Self { wait, pauses, news: Vec::new(), sent: VecDeque::new() }
    }

    pub fn wait(&self) -> Duration {
        self.wait
    }

    pub fn add(&mut self, about: About, project: i64, line: String, now: Instant) {
        self.gone(&about);
        let due = now + self.wait;
        self.news.push(News { about, project, line, due, tries: 0, out: false });
    }

    /// Answered, or no longer so.
    pub fn gone(&mut self, about: &About) {
        self.news.retain(|n| n.about != *about);
    }

    /// Somebody did something in this project, so they know the news. A question stays: it
    /// waits until it is answered.
    pub fn seen(&mut self, project: i64) {
        self.news.retain(|n| n.project != project || matches!(n.about, About::Question(..)));
    }

    pub fn clear(&mut self) {
        self.news.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.news.is_empty()
    }

    /// When there is something to send. `None`: nothing waits, so no timer is needed.
    pub fn next(&self) -> Option<Instant> {
        let due = self.news.iter().map(|n| n.due).min()?;
        let full = self.sent.front().filter(|_| self.sent.len() >= PER_HOUR);
        Some(full.map_or(due, |first| due.max(*first + HOUR)))
    }

    /// The message that is due, with what came shortly after its first line.
    pub fn take(&mut self, now: Instant) -> Option<Message> {
        self.next().filter(|t| *t <= now)?;
        let near = now + self.wait / 4;
        for n in &mut self.news {
            n.out = n.due <= near;
        }
        let all: Vec<_> = self.news.iter().filter(|n| n.out).collect();
        let lines = all.iter().take(LINES).map(|n| n.line.clone()).collect();
        let more = all.len().saturating_sub(LINES);
        Some(Message { project: all.first()?.project, lines, more })
    }

    pub fn sent(&mut self, now: Instant) {
        self.news.retain(|n| !n.out);
        self.sent.push_back(now);
        if self.sent.len() > PER_HOUR {
            self.sent.pop_front();
        }
    }

    /// It did not go out. What was answered in the meantime is not tried again. Returns
    /// whether anything is given up.
    pub fn failed(&mut self, again: bool, now: Instant) -> bool {
        let before = self.news.len();
        let pauses = self.pauses;
        self.news.retain_mut(|n| {
            if !std::mem::take(&mut n.out) {
                return true;
            }
            let Some(pause) = pauses.get(n.tries).filter(|_| again) else { return false };
            n.due = now + *pause;
            n.tries += 1;
            true
        });
        self.news.len() < before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: Duration = Duration::from_secs(60);

    fn start() -> (Rules, Instant) {
        (Rules::new(2 * MIN), Instant::now())
    }

    fn task(r: &mut Rules, project: i64, id: u32, now: Instant) {
        r.add(About::Task(project, id), project, format!("p{project} t{id}"), now);
    }

    fn lines(r: &mut Rules, now: Instant) -> Vec<String> {
        r.take(now).map_or(Vec::new(), |m| m.lines)
    }

    #[test]
    fn waits_then_sends_once_and_needs_no_timer() {
        let (mut r, t) = start();
        assert_eq!(r.next(), None);
        task(&mut r, 1, 1, t);
        assert_eq!(r.next(), Some(t + 2 * MIN));
        assert_eq!(r.take(t + MIN), None);
        assert_eq!(lines(&mut r, t + 2 * MIN), ["p1 t1"]);
        r.sent(t + 2 * MIN);
        assert!(r.next().is_none() && r.is_empty());
    }

    #[test]
    fn who_is_there_knows_the_news_but_a_question_waits_for_its_answer() {
        let (mut r, t) = start();
        let q = About::Question(1, "q1".into());
        r.add(q.clone(), 1, "question".into(), t);
        task(&mut r, 1, 1, t);
        task(&mut r, 2, 1, t);
        r.seen(1);
        assert_eq!(lines(&mut r, t + 2 * MIN), ["question", "p2 t1"]);
        // Answered while the message is on its way, which then fails: only the rest goes on.
        r.gone(&q);
        assert!(!r.failed(true, t + 2 * MIN));
        assert_eq!(lines(&mut r, t + 3 * MIN), ["p2 t1"]);
    }

    #[test]
    fn close_events_are_joined_and_newer_ones_replace_older_ones() {
        let (mut r, t) = start();
        task(&mut r, 1, 1, t);
        r.add(About::Task(1, 1), 1, "changed".into(), t + MIN / 6);
        task(&mut r, 1, 2, t + MIN / 2);
        task(&mut r, 1, 3, t + MIN);
        let due = t + MIN / 6 + 2 * MIN;
        assert_eq!(r.next(), Some(due));
        assert_eq!(lines(&mut r, due), ["changed", "p1 t2"]);
        // Something new about a task whose old news are on their way is not lost.
        r.add(About::Task(1, 2), 1, "newer".into(), due);
        r.sent(due);
        assert_eq!(lines(&mut r, due + 2 * MIN), ["p1 t3", "newer"]);
        r.sent(due + 2 * MIN);
        for i in 0..14 {
            task(&mut r, 1, i, t);
        }
        let m = r.take(t + 2 * MIN).unwrap();
        assert!(m.lines.len() == 10 && m.more == 4);
    }

    #[test]
    fn not_more_than_ten_in_an_hour_and_nothing_is_lost() {
        let (mut r, t) = start();
        for i in 0..10 {
            let at = t + MIN * i;
            task(&mut r, 1, i, at);
            assert!(r.take(at + 2 * MIN).is_some());
            r.sent(at + 2 * MIN);
        }
        task(&mut r, 1, 20, t + 12 * MIN);
        task(&mut r, 1, 21, t + 30 * MIN);
        let free = t + 2 * MIN + HOUR;
        assert_eq!(r.next(), Some(free));
        assert_eq!(r.take(free - MIN), None);
        assert_eq!(lines(&mut r, free), ["p1 t20", "p1 t21"]);
    }

    #[test]
    fn tries_again_with_growing_pauses_and_then_gives_up() {
        let (mut r, t) = start();
        task(&mut r, 1, 1, t);
        let mut now = t + 2 * MIN;
        for pause in [MIN / 2, 2 * MIN, 8 * MIN] {
            assert!(r.take(now).is_some());
            assert!(!r.failed(true, now));
            assert_eq!(r.next(), Some(now + pause));
            now += pause;
        }
        assert!(r.take(now).is_some());
        assert!(r.failed(true, now) && r.next().is_none());
        // Trying again makes no sense.
        task(&mut r, 1, 1, t);
        assert!(r.take(t + 2 * MIN).is_some() && r.failed(false, t + 2 * MIN) && r.is_empty());
    }
}
