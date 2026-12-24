// The setup page and the dashboard. Everything people typed goes in as text, never as HTML.

let token = sessionStorage.getItem("token"), me = null, name = "Bunker";

/** `el("p.dim", {title: "x"}, "text", child)` */
function el(what, props, ...inside) {
  const [tag, ...classes] = what.split(".");
  const e = document.createElement(tag);
  if (classes.length) e.className = classes.join(" ");
  if (props === null || typeof props !== "object" || props instanceof Node) inside.unshift(props);
  else for (const [k, v] of Object.entries(props)) k in e ? (e[k] = v) : e.setAttribute(k, v);
  e.append(...inside.filter((x) => x !== undefined && x !== null && x !== false));
  return e;
}

const note = el("div", { id: "note", role: "status" });
let noteTimer;
function say(text, bad = false) {
  clearTimeout(noteTimer);
  note.textContent = text;
  note.className = bad ? "bad" : "";
  if (text) noteTimer = setTimeout(() => say(""), bad ? 10000 : 4000);
}

async function ask(method, path, body) {
  const headers = {};
  if (token) headers.authorization = `Bearer ${token}`;
  if (body !== undefined) headers["content-type"] = "application/json";
  let answer;
  try {
    answer = await fetch(path, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) });
  } catch {
    throw new Error("The server did not answer. Is it still running?");
  }
  const data = await answer.json().catch(() => ({}));
  if (answer.status === 401 && me) {
    signOut();
    throw new Error("You were signed out. Sign in again.");
  }
  if (!answer.ok) throw new Error(data.error ?? `The server answered with an error (${answer.status}).`);
  return data;
}

/** Runs one action at a time per button, and says what went wrong. */
async function run(button, action) {
  if (button) button.disabled = true;
  try {
    await action();
  } catch (e) {
    say(e.message, true);
  }
  if (button) button.disabled = false;
}

function button(text, action, kind = "") {
  const b = el(`button${kind && "." + kind}`, { type: "button" }, text);
  b.onclick = () => run(b, action);
  return b;
}

/** A button that asks once more, in place, before it does something that hurts. */
function careful(text, question, action) {
  const box = el("span.buttons", {});
  const start = button(text, () => {
    const yes = button(text, async () => { await action(); reset(); }, "bad");
    box.replaceChildren(el("span", question), yes, button("Cancel", reset, "plain"));
    yes.focus();
  }, "plain");
  function reset() { box.replaceChildren(start); }
  reset();
  return box;
}

function form(kind, inside, submit, action) {
  const b = el("button.main", { type: "submit" }, submit);
  const f = el(kind, {}, ...inside, b);
  f.onsubmit = (e) => { e.preventDefault(); run(b, () => action(Object.fromEntries(new FormData(f)), f)); };
  return f;
}

function field(label, key, props = {}, help) {
  return el("label", el("span", label), el("input", { name: key, autocomplete: "off", ...props }), help && el("small", help));
}

function check(label, key, checked, help) {
  return el("label.check", el("input", { type: "checkbox", name: key, checked }), el("span", label, help && el("small", help)));
}

const copy = (text) => button("Copy", async () => {
  // Browsers only allow this on this computer or over https
  if (!navigator.clipboard) throw new Error("This browser can't copy from here. Select the text and copy it yourself.");
  await navigator.clipboard.writeText(text);
  say("Copied");
});

const size = (bytes) => bytes < 1e6 ? `${Math.ceil(bytes / 1e3)} KB` : bytes < 1e9 ? `${(bytes / 1e6).toFixed(1)} MB` : `${(bytes / 1e9).toFixed(1)} GB`;
const plural = (n, word) => `${n.toLocaleString()} ${word}${n === 1 ? "" : "s"}`;
function since(seconds) {
  if (seconds < 3600) return plural(Math.floor(seconds / 60), "minute");
  if (seconds < 86400) return plural(Math.floor(seconds / 3600), "hour");
  return plural(Math.floor(seconds / 86400), "day");
}

// The first start

function setupPage() {
  document.title = "Set up your server";
  const fromLink = location.hash.slice(1);
  document.body.replaceChildren(el("main.small",
    el("h1", "Set up your server"),
    form("form", [
      !/^[A-Z2-9-]{19}$/.test(fromLink) && field("Setup code", "code", { required: true }, "It is in the window the server runs in."),
      field("Name of your community", "name", { required: true, maxLength: 40 }),
      field("Your username", "username", { required: true, minLength: 3, maxLength: 24, autocomplete: "username" }, "3 to 24 letters, digits, dots, dashes or underscores. You will be the owner."),
      field("Your password", "password", { required: true, type: "password", minLength: 8, maxLength: 128, autocomplete: "new-password" }, "At least 8 characters."),
      check("Let other computers connect", "others", location.protocol !== "https:", "Turn this off to try things out on this computer only. Your system may ask whether to allow it."),
    ], "Set up", async (v) => {
      const done = await ask("POST", "/api/setup", { code: v.code ?? fromLink, name: v.name, username: v.username, password: v.password, others: !!v.others });
      signedIn(done);
      history.replaceState(null, "", "/admin#overview");
      // The server may just be moving to its new address
      await new Promise((r) => setTimeout(r, 700));
      await open();
      if (done.problem) say(done.problem, true);
    })), note);
}

// Signing in

function signedIn(answer) {
  token = answer.token;
  sessionStorage.setItem("token", token);
}

function signOut() {
  token = me = null;
  sessionStorage.removeItem("token");
  signInPage();
}

function signInPage() {
  document.title = `${name} dashboard`;
  document.body.replaceChildren(el("main.small",
    el("h1", name),
    el("p", "Sign in with an admin's account to manage this server."),
    form("form", [
      field("Username", "username", { required: true, autocomplete: "username" }),
      field("Password", "password", { required: true, type: "password", autocomplete: "current-password" }),
    ], "Sign in", async (v) => {
      signedIn(await ask("POST", "/api/auth/login", v));
      await open();
    })), note);
}

// The dashboard

const pages = {
  overview: ["Overview", overview],
  people: ["People", people],
  invites: ["Invites", invites],
  channels: ["Channels", channels],
  settings: ["Settings", settings],
  activity: ["Activity", activity],
};

const main = el("main", {});
const bar = el("header", {});

async function show() {
  const key = location.hash.slice(1) in pages ? location.hash.slice(1) : "overview";
  bar.replaceChildren(
    el("strong", name),
    el("nav", ...Object.entries(pages).map(([k, [label]]) => el("a", { href: `#${k}`, ...(k === key && { "aria-current": "page" }) }, label))),
    button("Sign out", async () => { await ask("POST", "/api/auth/logout").catch(() => {}); signOut(); }, "plain"));
  document.title = `${pages[key][0]} · ${name}`;
  try {
    const inside = await pages[key][1]();
    // Someone may have clicked on while this loaded
    if ((location.hash.slice(1) || "overview") === key || key === "overview") main.replaceChildren(el("h1", pages[key][0]), ...inside.filter(Boolean));
  } catch (e) {
    say(e.message, true);
  }
}

async function open() {
  name = (await ask("GET", "/health")).name;
  if (!token) return signInPage();
  try {
    me = (await ask("GET", "/api/auth/me")).user;
  } catch {
    return signOut();
  }
  if (me.role !== "admin") {
    await ask("POST", "/api/auth/logout").catch(() => {});
    signOut();
    return say("Only admins can use the dashboard.", true);
  }
  document.body.replaceChildren(bar, main, note);
  await show();
}

/** What to type in the app. Behind a proxy that is the address of this page. */
const address = (o) => (location.protocol === "https:" ? location.host : o.address);
const reach = (o) => location.protocol === "https:" ? "Anyone who can open this page"
  : o.otherComputers ? "Computers on your network. For people on the internet, see docs/HOSTING.md." : "Only this computer. Change it in Settings.";

async function overview() {
  const [o, u] = await Promise.all([ask("GET", "/api/admin/overview"), ask("GET", "/api/uploads/state")]);
  const calls = !o.calls ? "Off" : o.callsAnswer ? "On" : "The call server does not answer. See Settings.";
  return [
    u.paused && el("div", el("p", el("b", "Uploads are paused. "), u.reason ?? ""),
      button("Turn uploads on again", async () => { await ask("POST", "/api/uploads/resume"); await show(); }, "main")),
    el("dl",
      el("dt", "Address for the app"), el("dd", address(o) ?? "Not known"),
      el("dt", "Who can connect"), el("dd", reach(o)),
      el("dt", "Online now"), el("dd", `${o.online} of ${plural(o.people, "person").replace("persons", "people")}`),
      el("dt", "Messages"), el("dd", o.messages.toLocaleString()),
      el("dt", "Files"), el("dd", `${o.files.toLocaleString()} (${size(o.fileBytes)})`),
      el("dt", "Calls"), el("dd", calls),
      el("dt", "Running for"), el("dd", since(o.upSeconds)),
      el("dt", "Version"), el("dd", o.version)),
    !u.paused && careful("Pause uploads", "Nobody can send files until you turn this on again.", async () => { await ask("POST", "/api/uploads/pause"); await show(); }),
  ];
}

async function people() {
  const { users } = await ask("GET", "/api/users");
  const list = el("ul", {}, ...users.map(person));
  if (users.length < 10) return [list];
  const search = el("input", { type: "search", placeholder: "Find someone", ariaLabel: "Find someone" });
  search.oninput = () => {
    const words = search.value.trim().toLowerCase();
    [...list.children].forEach((li, i) => (li.hidden = !`${users[i].username} ${users[i].displayName}`.toLowerCase().includes(words)));
  };
  return [el("label", search), list];
}

function person(p) {
  const about = [p.owner ? "owner" : p.role === "admin" && "admin", p.disabled && "account off", p.timeoutUntil && `timed out until ${new Date(p.timeoutUntil).toLocaleString()}`, p.online && "online"].filter(Boolean).join(", ");
  const li = el("li", el("span.who", el("b", p.displayName), ` ${p.username} `, about && el("span.dim", `(${about})`)));
  const other = p.id !== me.id && !p.owner;
  if (!other) return li;
  const toggle = button("Change", () => {
    const old = li.querySelector("div.change");
    if (old) return void old.remove();
    const send = (path, body, done) => async () => { await ask("PUT", path, body); say(done); await show(); };
    li.append(el("div.change.buttons",
      p.role === "admin"
        ? careful("Remove admin", `Take admin rights from ${p.displayName}?`, send(`/api/users/${p.id}/role`, { role: "member" }, "Saved"))
        : careful("Make admin", `${p.displayName} could then do everything you can here.`, send(`/api/users/${p.id}/role`, { role: "admin" }, "Saved")),
      p.timeoutUntil
        ? button("End time-out", send(`/api/users/${p.id}/timeout`, { minutes: 0 }, "Saved"), "plain")
        : button("Time out for an hour", send(`/api/users/${p.id}/timeout`, { minutes: 60 }, "They can read but not post for an hour"), "plain"),
      p.disabled
        ? button("Turn account on", send(`/api/users/${p.id}/disabled`, { disabled: false }, "Saved"), "plain")
        : careful("Turn account off", `${p.displayName} will be signed out and can't come back until you turn it on.`, send(`/api/users/${p.id}/disabled`, { disabled: true }, "Saved")),
      form("form.row", [field("New password", "password", { type: "text", required: true, minLength: 8, maxLength: 128 })], "Set password", async (v, f) => {
        await ask("PUT", `/api/admin/users/${p.id}/password`, { newPassword: v.password });
        f.reset();
        say(`Saved. ${p.displayName} is signed out everywhere and signs in with it.`);
      }),
      form("form.row", [field("Name people see", "name", { value: p.displayName, required: true, maxLength: 32 })], "Rename", async (v) => {
        await ask("PUT", `/api/admin/users/${p.id}/display-name`, { displayName: v.name });
        await show();
      })));
  }, "plain");
  li.append(toggle);
  return li;
}

async function invites() {
  const [o, s] = await Promise.all([ask("GET", "/api/admin/overview"), ask("GET", "/api/admin/settings")]);
  const made = el("div", {}), open = el("p.dim", {});
  let left = o.openInvites;
  const count = () => (open.textContent = left ? `${plural(left, "one-person code")} not used yet.` : "");
  count();
  return [
    el("p", "To join, people open the app and make an account with this server's address and a code."),
    el("p", el("code", address(o) ?? "Address not known"), " ", address(o) && copy(address(o))),
    location.protocol !== "https:" && !o.otherComputers && el("p", "Only this computer can connect for now. Change that in Settings."),
    el("h2", "For one person"),
    el("p", "A code that makes one account. It is shown once."),
    made,
    button("Make a code", async () => {
      const { code } = await ask("POST", "/api/admin/invites");
      made.append(el("p.buttons", el("code", code), copy(code)));
      left++;
      count();
    }, "main"),
    open,
    left > 0 && careful("Cancel unused codes", "Every one-person code that nobody used stops working.", async () => { await ask("DELETE", "/api/admin/invites"); await show(); }),
    el("h2", "For everyone"),
    el("p", "Anyone with this code can make an account, any number of times. Change it if it got out. People who already joined stay."),
    el("p.buttons", el("code", s.inviteCode), copy(s.inviteCode)),
    s.fixed.includes("inviteCode")
      ? el("p.dim", "It is set by an environment variable on the server.")
      : careful("Change it", "The code above stops working.", async () => { await ask("POST", "/api/admin/invite-code"); await show(); }),
  ];
}

async function channels() {
  const all = (await ask("GET", "/api/channels")).channels.filter((c) => !c.dm && !c.serverId);
  const row = (c) => {
    const kind = [c.kind === "voice" ? "voice" : "text", c.private && "private", c.readonly && "only admins write"].filter(Boolean).join(", ");
    const li = el("li", el("span.who", el("b", c.name), " ", el("span.dim", `(${kind})`), c.topic && el("div.dim", c.topic)));
    if (c.pins) return li;
    const change = (path, body, method = "PATCH") => async () => { await ask(method, path, body); await show(); };
    li.append(
      button("Edit", () => {
        const old = li.querySelector("form");
        if (old) return void old.remove();
        li.append(form("form.row", [
          field("Name", "name", { value: c.name, required: true, maxLength: 32 }),
          field("Topic", "topic", { value: c.topic ?? "", maxLength: 120 }),
        ], "Save", (v) => change(`/api/channels/${c.id}`, v)()));
      }, "plain"),
      ...(c.kind === "text" ? [button(c.readonly ? "Let everyone write" : "Only admins write", change(`/api/channels/${c.id}/access`, { readonly: !c.readonly }), "plain")] : []),
      careful("Delete", "This deletes the channel and everything in it for good.", change(`/api/channels/${c.id}`, undefined, "DELETE")));
    return li;
  };
  const kind = el("label", el("span", "Kind"), el("select", { name: "kind" }, el("option", { value: "text" }, "Text"), el("option", { value: "voice" }, "Voice")));
  return [
    el("ul", {}, ...all.map(row)),
    el("h2", "New channel"),
    form("form.row", [field("Name", "name", { required: true, maxLength: 32, placeholder: "weekend-plans" }), field("Topic", "topic", { maxLength: 120 }), kind], "Make it", async (v) => {
      await ask("POST", "/api/channels", v);
      await show();
    }),
  ];
}

async function settings() {
  const [s, o] = await Promise.all([ask("GET", "/api/admin/settings"), ask("GET", "/api/admin/overview")]);
  const save = async (change, done = "Saved") => {
    await ask("PATCH", "/api/admin/settings", change);
    if (change.name !== undefined) name = (await ask("GET", "/health")).name;
    say(done);
    await show();
  };
  const fixed = (key) => s.fixed.includes(key);
  const f = (label, key, props, help) => field(label, key, { value: s[key], disabled: fixed(key), ...props }, fixed(key) ? "Set by an environment variable on the server." : help);
  const number = (label, key, help) => f(label, key, { type: "number", min: 0, required: true }, help);
  const [ip, port] = [s.addr.slice(0, s.addr.lastIndexOf(":")), s.addr.slice(s.addr.lastIndexOf(":") + 1)];

  const parts = [
    form("form", [f("Name of your community", "name", { required: true, maxLength: 40 })], "Save", (v) => save(v)),

    el("h2", "Who can connect"),
    fixed("addr")
      ? el("p", `The server answers on ${s.addr}. That is set by an environment variable on the server.`)
      : form("form", [
        check("Let other computers connect", "others", o.otherComputers),
        field("Port", "port", { type: "number", min: 1, max: 65535, required: true, value: port }, "People have to type the new address if you change it."),
      ], "Save", async (v) => {
        if (!v.others && location.protocol !== "https:" && !["localhost", "127.0.0.1", "[::1]"].includes(location.hostname)
          && !confirm("You use this page from another computer. You would lose the connection, and could only undo it on the server's own computer. Go on?")) return;
        const other = o.otherComputers ? ip : "0.0.0.0";
        await ask("PATCH", "/api/admin/settings", { addr: `${v.others ? other : "127.0.0.1"}:${v.port}` });
        const here = Number(location.port || (location.protocol === "https:" ? 443 : 80));
        if (here === Number(port) && v.port !== port) return void (location.port = v.port);
        await new Promise((r) => setTimeout(r, 700));
        say("Saved");
        await show();
      }),

    el("h2", "Calls"),
    ...callSettings(s, o, save),

    el("h2", "GIF search"),
    el("p", s.giphyKeys ? "People can search Giphy for GIFs." : "Without a key people can still send their own GIFs. To search Giphy too, make a free key at ",
      !s.giphyKeys && el("a", { href: "https://developers.giphy.com/dashboard/", target: "_blank", rel: "noreferrer" }, "developers.giphy.com"), !s.giphyKeys && " and paste it here."),
    fixed("giphyKeys") ? el("p.dim", "It is set by an environment variable on the server.")
      : s.giphyKeys ? careful("Remove the key", "Searching GIFs stops working.", () => save({ giphyKeys: "" }))
        : form("form.row", [field("Giphy API key", "giphyKeys", { required: true })], "Save", (v) => save(v)),

    el("h2", "Files and messages"),
    form("form", [
      number("Biggest file, in MB", "maxUploadMb", "0 means no limit."),
      number("Files bigger than this many GB need an admin", "approvalGb", "0 means they never do."),
      number("Pause uploads after this many GB", "burstGb", "Stops someone from filling your disk. 0 means never."),
      number("within this many minutes", "burstMinutes"),
      number("Delete messages and files after this many days", "retentionDays", "0 keeps everything. Pinned messages stay. What is deleted can't be brought back."),
    ], "Save", async (v) => {
      const days = Number(v.retentionDays);
      if (days && (!s.retentionDays || days < s.retentionDays) && !confirm(`Messages and files older than ${plural(days, "day")} are deleted for good within a few hours. Go on?`)) return;
      await save(v);
    }),
  ];
  return parts;
}

function callSettings(s, o, save) {
  if (s.fixed.includes("livekitKeys")) return [el("p", `LiveKit is set up by environment variables on the server. It ${o.callsAnswer ? "answers" : "does not answer"}.`)];
  const off = careful("Turn calls off", "Nobody can call or join a voice channel.", () => save({ livekitKeys: "", livekitOwn: "0", livekitUrl: "" }));
  const program = el("ol",
    el("li", el("span.who", "Download LiveKit for the server's system from ", el("a", { href: "https://github.com/livekit/livekit/releases", target: "_blank", rel: "noreferrer" }, "github.com/livekit/livekit"), " and unpack it.")),
    el("li", el("span.who", "Put the livekit-server program in this folder: ", el("code", o.callsFolder ?? "next to this server's program"))));
  if (s.livekitOwn) return [
    el("p", o.callsAnswer ? "Calls are on. This server runs LiveKit itself." : o.callsProgram ? "LiveKit is starting. If this stays, look in livekit.log in the data folder." : "Almost there. Calls need one more program, LiveKit. This server starts it as soon as it is there."),
    ...(o.callsProgram ? [] : [program]),
    ...(o.callsAnswer ? [] : [button("Check again", show)]),
    form("form", [field("Address for calls from the internet", "livekitUrl", { value: s.livekitUrl, placeholder: "wss://calls.example.com", disabled: s.fixed.includes("livekitUrl") }, "Leave this empty if everyone is on your own network.")], "Save", (v) => save(v)),
    off,
  ];
  if (s.calls) return [el("p", o.callsAnswer ? "Calls are on, with a LiveKit server you run yourself." : "Your LiveKit server does not answer."), !o.callsAnswer && button("Check again", show), off];
  return [
    el("p", "Calls and screen sharing use a free program called LiveKit. This server can run it for you."),
    button("Turn calls on", async () => { await ask("POST", "/api/admin/calls"); await new Promise((r) => setTimeout(r, 1500)); await show(); }, "main"),
    el("details", el("summary", "I run LiveKit myself"), form("form", [
      field("Key and secret", "livekitKeys", { required: true, type: "password", placeholder: "key: secret" }),
      field("Address", "livekitUrl", { placeholder: "wss://calls.example.com" }, "Leave this empty if it runs on this computer."),
    ], "Save", (v) => save(v))),
  ];
}

async function activity() {
  const { entries } = await ask("GET", "/api/admin/audit?limit=200");
  if (!entries.length) return [el("p", "What admins do shows up here.")];
  return [el("ul", {}, ...entries.map((e) => el("li",
    el("span.who", el("b", e.actor ?? "Someone"), ` ${e.did} `, e.target && el("b", e.target), e.detail && ` (${e.detail})`),
    el("time.dim", new Date(e.at).toLocaleString()))))];
}

addEventListener("hashchange", () => me && show());

try {
  if ((await ask("GET", "/api/setup")).needed) setupPage();
  else {
    if (location.pathname === "/setup") history.replaceState(null, "", "/admin");
    await open();
  }
} catch (e) {
  document.body.replaceChildren(note);
  say(e.message, true);
}
