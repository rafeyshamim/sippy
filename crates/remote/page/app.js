"use strict";
// Everything from the laptop is shown as text, never as HTML.
const $ = (id) => document.getElementById(id);
const make = (tag, cls, text) => {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text !== undefined) e.textContent = text;
  return e;
};
// `heard`: the last sign of life; the server gives one every 15 seconds.
let source, heard = 0, stream = "", tasks = [], questions = [], partial = "", busy = false;
// The part after "#" never leaves the phone by itself; it is sent once, for pairing.
let pairing = location.hash.slice(1);
if (pairing) history.replaceState(null, "", "/");
addEventListener("hashchange", () => location.reload());

const note = (t) => { $("note").textContent = t || ""; };

async function call(path, body) {
  try {
    const r = await fetch(path, body === undefined ? {} : { method: "POST", body: JSON.stringify(body) });
    const v = await r.json();
    return { ok: r.ok, status: r.status, v };
  } catch {
    return { ok: false, status: 0, v: { error: "The laptop does not answer. Is it on and in the same network?" } };
  }
}

let again;
async function start() {
  const { ok, v } = await call("/api/state");
  clearTimeout(again);
  if (!ok) {
    // A phone that wakes up has no network yet. Whoever is inside stays there.
    if ($("chat").hidden) { show(false); $("hint").textContent = v.error; } else note(v.error);
    again = setTimeout(start, 3000);
    return;
  }
  if (!v.in) {
    show(false);
    $("hint").textContent = pairing ? `Pair this phone with ${v.host}.`
      : v.paired ? `Log in to ${v.host}.`
      : `This phone is not paired. Run "sippy remote" on the laptop and scan the code it shows.`;
    $("codeform").hidden = !pairing && !v.paired;
    return;
  }
  const list = $("project"), old = localStorage.getItem("project");
  list.replaceChildren(...v.projects.map((p) => {
    const o = make("option");
    o.value = p.id;
    o.dataset.name = p.name;
    label(o, p);
    return o;
  }));
  if (v.projects.some((p) => p.id === old)) list.value = old;
  show(true);
  if (v.projects.length) open(); else note("Open a project with sippy on the laptop first.");
}

function label(o, p) {
  const text = o.dataset.name + (p.waiting ? ` (${p.waiting} waiting)` : p.busy ? " (working)" : "");
  if (o.textContent !== text) o.textContent = text;
}

function show(inside) {
  for (const id of ["top", "chat", "bottom"]) $(id).hidden = !inside;
  $("login").hidden = inside;
  if (!inside && source) { source.close(); source = undefined; }
}

function open() {
  if (source) source.close();
  stream = "";
  localStorage.setItem("project", $("project").value);
  source = new EventSource("/api/events?p=" + $("project").value);
  forget();
  heard = Date.now();
  source.addEventListener("projects", (e) => {
    heard = Date.now();
    const list = JSON.parse(e.data);
    for (const o of $("project").options) label(o, list.find((p) => p.id === o.value) || {});
  });
  source.addEventListener("stream", (e) => { forget(); stream = e.data; note(); });
  source.onmessage = (e) => apply(JSON.parse(e.data));
  source.onerror = () => {
    stream = "";
    note("Connection lost. Trying again.");
    // Closed for good: probably logged out.
    if (source && source.readyState === EventSource.CLOSED) setTimeout(start, 1500);
  };
}

// Other projects and a restarted daemon use the same numbers for other questions and tasks.
function forget() {
  tasks = []; questions = [];
  drawTasks(); drawQuestions();
}

async function send(r, to = stream) {
  // Before, not after: a refusal of the daemon can be here sooner than the answer to this call.
  note();
  const a = await call("/api/send?s=" + to, r);
  if (a.status === 401) start();
  if (!a.ok) note(a.v.error);
  return a.ok;
}

function apply(r) {
  switch (r.t) {
    case "welcome":
      $("items").replaceChildren();
      r.items.forEach(item);
      tasks = r.tasks; questions = r.approvals; partial = r.partial; busy = r.busy;
      info = r.info; branch = r.branch; quotas = r.quotas; drawFacts();
      if (!r.trusted) note("The project's settings changed. Open sippy on the laptop and agree first.");
      if (r.problem) note(r.problem);
      drawTasks(); drawQuestions(); drawPartial(true);
      break;
    case "item": item(r); if (r.kind === "assistant") partial = ""; drawPartial(); break;
    case "delta": partial += r.text; drawPartial(); break;
    case "busy": busy = r.on; if (!busy) partial = ""; drawPartial(); break;
    case "task": {
      const i = tasks.findIndex((t) => t.id === r.id), old = tasks[i];
      if (i < 0) tasks.push(r); else tasks[i] = r;
      // A worker changes its note all the time; new buttons each time would slip from under
      // a finger and take the focus away.
      if (old && ["state", "title", "added", "removed", "checks"].every((k) => old[k] === r[k])) {
        $("t" + r.id).textContent = about(r);
      } else drawTasks();
      break;
    }
    case "approval": questions.push(r); drawQuestions(); break;
    case "approval_gone": questions = questions.filter((q) => q.id !== r.id); drawQuestions(); break;
    case "page": page(r); break;
    case "error": note(r.text); break;
    case "info": info = r; drawFacts(); break;
    case "quota": quotas = [...quotas.filter((q) => q.window !== r.window), r]; drawFacts(); break;
    case "cleared": $("items").replaceChildren(); partial = ""; drawPartial(); break;
  }
  const working = busy || tasks.some((t) => ["queued", "running", "checking"].includes(t.state));
  label($("project").selectedOptions[0], { waiting: questions.length, busy: working });
}

// One line: the branch, what is not committed, the model, the tokens, the fullest plan window.
let info, branch, quotas = [];
function drawFacts() {
  if (!info) return; // an older daemon does not send it
  const n = info.input_tokens + info.output_tokens;
  const plan = Math.max(...quotas.map((q) => q.blocked ? 100 : q.percent || 0));
  $("facts").textContent = [
    info.branch,
    info.dirty ? `${info.dirty} not committed` : "all committed",
    info.model,
    n > 999 ? `${Math.round(n / 1000)}k tokens` : `${n} tokens`,
    plan > 0 && `plan ${Math.round(plan)}%`,
  ].filter(Boolean).join(" · ");
}

// Whether the reader is at the end. Questions, tasks and the keyboard take room from the
// conversation; only scrolling up by hand changes this.
let follow = true, lastTop = 0;
const toEnd = () => { const c = $("chat"); follow = true; c.scrollTop = c.scrollHeight; };
$("chat").onscroll = () => {
  const c = $("chat");
  if (c.scrollHeight - c.scrollTop - c.clientHeight < 80) follow = true;
  else if (c.scrollTop < lastTop) follow = false;
  lastTop = c.scrollTop;
};
new ResizeObserver(() => { if (follow) toEnd(); }).observe($("chat"));

function item(i) {
  $("items").append(make("div", i.kind, i.text));
  if (follow) toEnd();
}

function drawPartial(jump) {
  $("partial").textContent = partial || (busy ? "…" : "");
  $("stop").hidden = !busy;
  if (jump || follow) toEnd();
}

const cards = new Map();
function drawQuestions() {
  for (const [id, card] of cards) {
    if (!questions.some((q) => q.id === id)) { card.remove(); cards.delete(id); }
  }
  // An answer goes only to where its question came from.
  const from = stream;
  for (const q of questions) {
    if (cards.has(q.id)) continue;
    const card = make("div", "card"), row = make("div", "row");
    card.append(make("strong", "", `${q.who} asks: ${q.tool}`), make("pre", "", q.detail), row);
    const buttons = [["Yes", "yes", true], ["No", "no", false]].map(([text, cls, allow]) => {
      const b = make("button", cls, text);
      // It may appear right under a finger that was about to tap something else.
      b.disabled = true;
      setTimeout(() => { b.disabled = false; }, 1200);
      b.onclick = async () => {
        buttons.forEach((x) => { x.disabled = true; });
        const ok = await send({ t: "answer", id: q.id, allow, always: false, reason: "" }, from);
        if (!ok) buttons.forEach((x) => { x.disabled = false; });
      };
      return b;
    });
    row.append(...buttons);
    $("questions").append(card);
    cards.set(q.id, card);
  }
}

const names = { needs_user: "needs you" };
const closed = ["done", "merged", "discarded"];
const about = (t) => `${names[t.state] || t.state} · ${t.note}`;
function drawTasks() {
  const open = tasks.filter((t) => !closed.includes(t.state));
  $("taskbox").hidden = !tasks.length;
  $("taskbox").querySelector("summary").textContent =
    open.length ? open.map((t) => `T${t.id} ${names[t.state] || t.state}`).join(" · ") : "Tasks";
  $("tasks").replaceChildren(...[...open, ...tasks.filter((t) => closed.includes(t.state)).reverse()].map((t) => {
    const box = make("div", "task"), row = make("div", "row");
    const add = (text, f) => { const b = make("button", "", text); b.onclick = f; row.append(b); };
    const n = { task: t.id };
    const sure = (text, r) => () => { if (confirm(text)) send(r); };
    const checks = t.checks === true ? "checks passed" : t.checks === false ? "CHECKS FAILED" : "NOT checked";
    add("Log", () => send({ t: "log", ...n }));
    if (t.added + t.removed) add("Diff", () => send({ t: "diff", ...n }));
    // The branch of the moment you are asked: a yes counts for no other one.
    if (t.state === "ready") add("Merge", () => {
      const into = info.branch || branch;
      sure(`Merge T${t.id} into ${into}? ${t.title}, +${t.added} −${t.removed}, ${checks}`, { t: "merge", ...n, into })();
    });
    if (["running", "checking", "queued"].includes(t.state)) add("Stop", () => send({ t: "task_stop", ...n }));
    if (["paused", "failed"].includes(t.state)) add("Go on", () => send({ t: "task_resume", ...n }));
    if (!closed.includes(t.state)) {
      add("Write", () => { const text = prompt(`To the worker of T${t.id}`); if (text) send({ t: "task_say", ...n, text }); });
      if (!["running", "checking"].includes(t.state)) add("Discard", sure(`Discard T${t.id} and its changes?`, { t: "discard", ...n }));
    }
    const now = make("div", "tool", about(t));
    now.id = "t" + t.id;
    box.append(make("div", "", `T${t.id} ${t.title}`), now, row);
    return box;
  }));
}

function page(r) {
  const d = $("page"), pre = d.querySelector("pre");
  d.querySelector("h2").textContent = r.title;
  if (r.diff) {
    const lines = r.body.split("\n"), rest = lines.length - 5000;
    pre.replaceChildren(...lines.slice(0, 5000).map((l) =>
      make("div", l.startsWith("+") ? "add" : l.startsWith("-") ? "del" : "", l || " ")));
    if (rest > 0) pre.append(make("div", "error", `… ${rest} more lines; read them on the laptop.`));
  } else pre.textContent = r.body;
  if (!d.open) d.showModal();
}

$("codeform").onsubmit = async (e) => {
  e.preventDefault();
  const code = $("code").value;
  $("code").value = "";
  const a = pairing ? await call("/api/pair", { token: pairing, code }) : await call("/api/login", { code });
  if (a.ok) { pairing = ""; start(); } else $("hint").textContent = a.v.error;
};
$("say").onsubmit = async (e) => {
  e.preventDefault();
  const text = $("text").value;
  if (!text.trim()) return;
  // Emptied at once, so that a second tap finds nothing to send.
  $("text").value = "";
  if (await send({ t: "say", text })) toEnd();
  else $("text").value = [text, $("text").value].filter(Boolean).join("\n");
};
$("stop").onclick = () => send({ t: "interrupt" });
$("project").onchange = open;
$("close").onclick = () => $("page").close();
$("logout").onclick = async () => { await call("/api/logout", {}); start(); };
// An iPhone stops pages in the background. Coming back needs a fresh look.
document.addEventListener("visibilitychange", () => {
  if (!document.hidden && !$("chat").hidden && (!source || source.readyState !== EventSource.OPEN || Date.now() - heard > 20000)) start();
});
// A connection can also end without a sign, for example when the laptop changes its network.
setInterval(() => {
  if (document.hidden || $("chat").hidden || Date.now() - heard < 40000) return;
  heard = Date.now();
  start();
}, 5000);
start();
