//! The page in a real browser of iPhone size. Needs Chrome, Chromium or Brave; the browser gets
//! a profile of its own and is told what to do through a pipe.

use super::*;
use std::{
    process::{ChildStdin, ChildStdout},
    sync::{Mutex, MutexGuard},
};

struct Browser {
    child: Child,
    to: ChildStdin,
    from: BufReader<ChildStdout>,
    n: u64,
    session: Option<String>,
    /// One browser at a time is enough for a small computer.
    _alone: MutexGuard<'static, ()>,
}

fn find() -> Option<PathBuf> {
    let names = ["google-chrome", "chromium", "chromium-browser", "brave"];
    let path = std::env::var_os("PATH")?;
    let all = names.iter().flat_map(|n| std::env::split_paths(&path).map(move |d| d.join(n)));
    all.into_iter().find(|p| p.is_file())
}

impl Browser {
    /// `None` without a browser. That must not go unnoticed in CI.
    fn new(w: &World) -> Option<Self> {
        static ALONE: Mutex<()> = Mutex::new(());
        let Some(program) = find() else {
            assert!(std::env::var_os("CI").is_none(), "no browser");
            eprintln!("skipped: no browser");
            return None;
        };
        let alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        let home = w.dir.join("browser");
        fs::create_dir_all(&home).unwrap();
        // The browser reads orders from 3 and answers on 4.
        let mut child = Command::new("sh")
            .args(["-c", "exec \"$0\" \"$@\" 3<&0 4>&1 </dev/null >/dev/null 2>&1"])
            .arg(program)
            .args(["--headless=new", "--remote-debugging-pipe", "--ignore-certificate-errors"])
            .args(["--no-first-run", "--password-store=basic", "--disable-gpu"])
            .args(["--disable-background-networking", "--disable-component-update"])
            .arg(format!("--user-data-dir={}", home.display()))
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_CACHE_HOME", home.join("cache"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let (to, from) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
        let from = BufReader::new(from);
        let mut b = Self { child, to, from, n: 0, session: None, _alone: alone };
        let target = b.order("Target.createTarget", json!({"url": "about:blank"}));
        let target = json!({"targetId": target["targetId"], "flatten": true});
        let s = b.order("Target.attachToTarget", target);
        b.session = Some(s["sessionId"].as_str().unwrap().into());
        b.size(390, 844);
        b.order("Emulation.setTouchEmulationEnabled", json!({"enabled": true}));
        Some(b)
    }

    fn order(&mut self, method: &str, params: Value) -> Value {
        self.n += 1;
        let mut m = json!({"id": self.n, "method": method, "params": params});
        if let Some(s) = &self.session {
            m["sessionId"] = json!(s);
        }
        self.to.write_all(format!("{m}\0").as_bytes()).unwrap();
        loop {
            let mut answer = Vec::new();
            self.from.read_until(0, &mut answer).unwrap();
            assert_eq!(answer.pop(), Some(0), "the browser ended");
            let mut v: Value = serde_json::from_slice(&answer).unwrap();
            if v["id"] == self.n {
                assert!(v["error"].is_null(), "{method}: {v}");
                return v["result"].take();
            }
        }
    }

    fn size(&mut self, width: u32, height: u32) {
        let screen =
            json!({"width": width, "height": height, "deviceScaleFactor": 2, "mobile": true});
        self.order("Emulation.setDeviceMetricsOverride", screen);
    }

    fn open(&mut self, url: &str) {
        self.order("Page.navigate", json!({"url": url}));
    }

    /// The value of an expression on the page; waits if it is a promise.
    #[track_caller]
    fn js(&mut self, expression: &str) -> Value {
        let ask = json!({"expression": expression, "awaitPromise": true, "returnByValue": true, "userGesture": true});
        let mut v = self.order("Runtime.evaluate", ask);
        assert!(v["exceptionDetails"].is_null(), "{expression}: {v}");
        v["result"]["value"].take()
    }

    #[track_caller]
    fn until(&mut self, expression: &str) {
        let end = Instant::now() + LIMIT;
        // While a page loads, its names are not there yet.
        while self.js(&format!("(() => {{ try {{ return !!({expression}) }} catch {{}} }})()"))
            != json!(true)
        {
            let seen = "document.body.innerText.slice(0, 600)";
            assert!(Instant::now() < end, "{expression}\n{}", self.js(seen));
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn pair(&mut self, page: &Page) {
        let token = page.safe.new_pairing().unwrap();
        self.open(&format!("https://localhost:{}/#{token}", page.port));
        self.until("!$('login').hidden && pairing");
        let code = page.code(0);
        self.js(&format!("$('code').value = '{code}'; $('codeform').requestSubmit()"));
        self.live();
    }

    /// Connected, and the first message was drawn.
    fn live(&mut self) {
        self.until("!$('chat').hidden && stream && source.readyState === 1");
        std::thread::sleep(Duration::from_millis(60));
    }

    fn say(&mut self, text: &str) {
        self.js(&format!("$('text').value = {}; $('say').requestSubmit()", json!(text)));
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.to.write_all(b"{\"id\":0,\"method\":\"Browser.close\"}\0");
        let end = Instant::now() + LIMIT;
        while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `document.hidden` as when the phone is put away or taken up again.
const AWAY: &str = "(() => { Object.defineProperty(document, 'hidden', {configurable: true, get: () => true}); \
    document.dispatchEvent(new Event('visibilitychange')) })()";
const BACK: &str =
    "(() => { delete document.hidden; document.dispatchEvent(new Event('visibilitychange')) })()";
const SLOW: &str = "globalThis.quick ??= fetch; fetch = async (...a) => { \
    await new Promise((r) => setTimeout(r, 200)); return quick(...a) }";
const USERS: &str = "[...document.querySelectorAll('#items > .user')].map((e) => e.textContent)";

#[test]
fn a_tap_answers_the_question_on_the_screen() {
    let mut w = World::new("checks = []");
    let mut l = w.trusted();
    let beta = w.dir.join("beta");
    fs::create_dir(&beta).unwrap();
    assert!(
        Command::new("git").args(["init", "-q"]).current_dir(&beta).status().unwrap().success()
    );
    let mut m = w.try_client(&beta).unwrap();
    m.send(Request::Trust { yes: true });
    // Both projects count their questions from the start, and so does a new daemon.
    l.say("ask ls");
    m.say("ask rm x");
    assert_eq!(l.approval().id, m.approval().id);
    let page = w.page();
    let Some(mut b) = Browser::new(&w) else { return };
    b.pair(&page);
    let cards = "[...document.querySelectorAll('.card pre')].map((e) => e.textContent).join()";
    b.js("$('project').selectedIndex = [...$('project').options].findIndex((o) => o.textContent.startsWith('projekt')); $('project').onchange()");
    b.until(&format!("{cards} === 'ls'"));
    b.js("$('project').selectedIndex = 1 - $('project').selectedIndex; $('project').onchange()");
    assert_eq!(b.js(cards), "", "the old project's question is still there");
    b.live();
    assert_eq!(b.js(cards), "rm x");

    // The daemon is replaced while the page is open.
    b.js("$('project').selectedIndex = 1 - $('project').selectedIndex; $('project').onchange()");
    b.until(&format!("{cards} === 'ls'"));
    w.kill();
    w.start();
    let mut l = w.client();
    l.say("ask rm y");
    l.approval();
    b.until("!stream");
    b.live();
    assert_eq!(b.js(cards), "rm y");
}

#[test]
fn a_refusal_is_shown() {
    let w = World::new("checks = []");
    w.trusted();
    let page = w.page();
    let Some(mut b) = Browser::new(&w) else { return };
    b.pair(&page);
    for _ in 0..5 {
        b.js("send({t: 'merge', task: 9, into: 'main'})");
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(b.js("$('note').textContent"), "there is no T9");
    }
}

#[test]
fn a_yes_on_the_phone_counts_for_the_branch_it_named() {
    let w = World::new("checks = []");
    let mut l = w.trusted();
    l.create("write b.txt x");
    l.task(1, TaskState::Ready);
    let page = w.page();
    let Some(mut b) = Browser::new(&w) else { return };
    b.pair(&page);
    let tap = "[...document.querySelectorAll('#tasks button')].find((x) => x.textContent === 'Merge').click()";
    // The branch changes, and the page hears of it, while the question is open.
    b.js("globalThis.asked = []; confirm = (q) => { asked.push(q); info = {...info, branch: 'other'}; return true; }");
    w.git(&["checkout", "-q", "-b", "other"]);
    b.js(tap);
    b.until("$('note').textContent.includes('on other now, not on main')");
    assert!(b.js("asked[0]").as_str().unwrap().starts_with("Merge T1 into main? Change a file"));
    assert_eq!(w.git(&["log", "--format=%s", "other"]), "first");
    // Asked again, for the branch of now.
    b.js(tap);
    l.task(1, TaskState::Merged);
    assert_eq!(b.js("asked.length"), 2);
    assert_eq!(w.git(&["log", "-1", "--format=%s", "other"]), "Change a file");
}

#[test]
fn a_message_goes_out_once_and_nothing_typed_is_lost() {
    let w = World::new("checks = []");
    w.trusted();
    let page = w.page();
    let Some(mut b) = Browser::new(&w) else { return };
    b.pair(&page);
    b.js(SLOW);
    b.say("echo one");
    b.js("$('say').requestSubmit(); $('text').value = 'typed meanwhile'");
    b.until("$('items').textContent.includes('one') && !busy");
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(b.js(USERS), json!(["echo one"]));
    assert_eq!(b.js("$('text').value"), "typed meanwhile");
    // What could not be sent comes back.
    b.js("fetch = () => Promise.reject(new Error())");
    b.say("echo two");
    b.until("$('note').textContent.includes('does not answer')");
    assert_eq!(b.js("$('text').value"), "echo two");
}

#[test]
fn a_phone_that_wakes_up_before_its_network() {
    let w = World::new("checks = []");
    w.trusted();
    let page = w.page();
    let Some(mut b) = Browser::new(&w) else { return };
    b.pair(&page);
    b.js("$('text').value = 'half a thought'");
    b.js(AWAY);
    // iOS closes the connections of a page in the background.
    b.js("globalThis.quick = fetch; fetch = () => Promise.reject(new Error()); source.close()");
    b.js(BACK);
    b.until("$('note').textContent.includes('does not answer')");
    assert_eq!(b.js("$('chat').hidden"), false);
    b.js("source = undefined; stream = ''; fetch = quick");
    b.live();
    assert_eq!(b.js("$('text').value"), "half a thought");
}

#[test]
fn a_dead_connection_is_noticed() {
    let w = World::new("checks = []");
    let mut l = w.trusted();
    let page = w.page();
    let Some(mut b) = Browser::new(&w) else { return };
    b.pair(&page);
    // It looks open, but nothing comes any more; not even the signs of life.
    b.js("source.close(); source = {readyState: 1, close() {}}; heard = Date.now() - 60000");
    l.say("echo while you slept");
    l.idle();
    b.until("$('items').textContent.includes('while you slept')");
}

#[test]
fn long_pages_can_be_closed_and_say_what_is_missing() {
    let w = World::new("checks = []");
    let mut l = w.trusted();
    l.create("sh seq 7000 > b.txt");
    l.task(1, TaskState::Ready);
    let page = w.page();
    let Some(mut b) = Browser::new(&w) else { return };
    b.pair(&page);
    b.js("send({t: 'diff', task: 1})");
    b.until("$('page').open");
    b.js("$('page').scrollTop = 1e9");
    let end = b.js("$('page').querySelector('pre').lastChild.textContent");
    assert!(end.as_str().unwrap().contains("more lines"), "{end}");
    let close = b.js("(() => { const r = $('close').getBoundingClientRect(); return r.top >= 0 && r.bottom <= innerHeight })()");
    assert_eq!(close, true, "Close is out of reach");
}

#[test]
fn the_end_of_the_conversation_stays_in_sight() {
    let w = World::new("checks = []");
    let mut l = w.trusted();
    for i in 0..15 {
        l.say(&format!("echo message {i}"));
        l.idle();
    }
    let page = w.page();
    let Some(mut b) = Browser::new(&w) else { return };
    b.size(375, 667);
    b.pair(&page);
    let last = "$('items').lastChild.getBoundingClientRect().bottom <= $('chat').getBoundingClientRect().bottom";
    b.until(last);
    l.create("script ask rm x ; ask y");
    b.until("document.querySelector('.card')");
    b.js("$('taskbox').open = true");
    b.until(last);
    l.say("echo news");
    b.until(&format!("$('items').lastChild.textContent === 'news' && {last}"));
    // The keyboard takes its part of the screen; the text field must not go with it.
    b.size(375, 400);
    b.until("(() => { const r = $('send').getBoundingClientRect(); return r.top > 0 && r.bottom <= innerHeight })()");
    // Whoever reads further up is left alone.
    b.js("$('chat').scrollTop = 0");
    std::thread::sleep(Duration::from_millis(100));
    l.say("echo more");
    b.until("$('items').lastChild.textContent === 'more'");
    assert_eq!(b.js("$('chat').scrollTop"), 0);
}

#[test]
fn buttons_of_a_busy_task_stay_and_labels_are_true() {
    let w = World::new("checks = []");
    let mut l = w.trusted();
    let page = w.page();
    let Some(mut b) = Browser::new(&w) else { return };
    b.pair(&page);
    l.create(&format!("script {} slow", "tool ; sh sleep 0.05 ; ".repeat(40)));
    b.until("tasks[0].state === 'running' && tasks[0].note.includes('ls -la')");
    b.js("$('taskbox').open = true; document.querySelector('.task button').focus()");
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(b.js("document.activeElement.textContent"), "Log");
    b.until("document.querySelector('.task .tool').textContent.includes('ls -la')");
    b.js("send({t: 'task_stop', task: 1})");
    b.until("tasks[0].state === 'paused'");

    let label = "$('project').selectedOptions[0].textContent";
    b.say("ask x");
    b.until(&format!("{label} === 'projekt ü (1 waiting)'"));
    b.js("send({t: 'answer', id: questions[0].id, allow: false, always: false, reason: ''})");
    b.until(&format!("{label} === 'projekt ü'"));

    // Another link in the same tab.
    b.js("location.hash = 'abc'");
    b.until("location.hash === '' && pairing === 'abc'");
}

#[test]
fn everything_can_be_read_and_hit() {
    let w = World::new("checks = []");
    let mut l = w.trusted();
    l.say("tool");
    l.idle();
    l.say("limit");
    l.idle();
    l.create("write a.txt two");
    l.task(1, TaskState::Ready);
    l.say("ask x");
    let page = w.page();
    let Some(mut b) = Browser::new(&w) else { return };
    b.pair(&page);
    b.until("document.querySelector('.card')");
    b.js("$('taskbox').open = true; send({t: 'diff', task: 1})");
    b.until("$('page').open");
    // WCAG's formula; 4.5 is what normal text needs.
    let contrast = "(() => {
      const c = document.createElement('canvas').getContext('2d', {willReadFrequently: true});
      const rgb = (x) => { c.fillStyle = 'Canvas'; c.fillStyle = x; c.fillRect(0, 0, 1, 1); return [...c.getImageData(0, 0, 1, 1).data]; };
      const light = (x) => { const [r, g, b] = rgb(x).map((v) => (v /= 255) <= .04045 ? v / 12.92 : ((v + .055) / 1.055) ** 2.4); return .2126 * r + .7152 * g + .0722 * b; };
      const back = (e) => { for (; e; e = e.parentElement) { const b = getComputedStyle(e).backgroundColor; if (b !== 'rgba(0, 0, 0, 0)') return b; } };
      return [...document.querySelectorAll('.tool, .info, .error, #note, #logout, .add, .del, .yes, .no')].map((e) => {
        const [a, b] = [light(getComputedStyle(e).color), light(back(e) || 'white')].sort((x, y) => y - x);
        return [e.className || e.id, Math.round((a + .05) / (b + .05) * 10) / 10];
      }).filter((x) => x[1] < 4.5);
    })()";
    let small = "[...document.querySelectorAll('button, select, input, textarea, summary')].filter((e) => e.checkVisibility() \
        && e.getBoundingClientRect().height < 44).map((e) => e.id || e.tagName)";
    for scheme in ["light", "dark"] {
        let feature = json!({"name": "prefers-color-scheme", "value": scheme});
        b.order("Emulation.setEmulatedMedia", json!({"features": [feature]}));
        assert_eq!(b.js(contrast), json!([]), "{scheme}: too little contrast");
    }
    assert_eq!(b.js(small), json!([]), "too small for a finger");
    let names = b.js("[!!$('page').getAttribute('aria-labelledby'), !!document.querySelector('#top h1'), $('chat').tabIndex]");
    assert_eq!(names, json!([true, true, 0]));
}

#[test]
fn a_line_with_the_useful_facts() {
    let w = World::new("checks = []");
    w.put("new.txt", "x");
    let mut l = w.trusted();
    let page = w.page();
    let Some(mut b) = Browser::new(&w) else { return };
    b.size(375, 667);
    b.pair(&page);
    let facts = "$('facts').textContent";
    b.until(&format!("/^main · [1-9]\\d* not committed · /.test({facts})"));
    // It follows what happens, and keeps to one line whatever a branch is called.
    l.say("echo hello");
    b.until(&format!("/ \\d+k? tokens/.test({facts})"));
    // The imitated agent has no plan.
    b.js("for (const [window, percent] of [['week', 12], ['day', 80], ['day', 45.4]]) apply({t: 'quota', window, percent, blocked: false})");
    b.until(&format!("{facts}.endsWith(' · plan 45%')"));
    let name = "a-very-long-name-for-a-branch-".repeat(4);
    w.git(&["checkout", "-qb", &name]);
    l.say("echo again");
    b.until(&format!("{facts}.startsWith('a-very')"));
    assert_eq!(b.js("$('facts').getBoundingClientRect().height < 30"), true);
    assert_eq!(b.js("document.documentElement.scrollWidth <= innerWidth"), true);
}
