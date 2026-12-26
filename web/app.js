import { Terminal } from "/vendor/xterm.mjs";
import { FitAddon } from "/vendor/addon-fit.mjs";

const WS_TAG_PTY_SNAPSHOT = 0x01;
const WS_TAG_PTY_OUTPUT = 0x02;
const WS_TAG_PTY_INPUT = 0x03;

const encoder = new TextEncoder();

const loginView = document.getElementById("login-view");
const loginForm = document.getElementById("login-form");
const passwordInput = document.getElementById("password-input");
const loginError = document.getElementById("login-error");
const appView = document.getElementById("app-view");
const botSelect = document.getElementById("bot-select");
const connStatus = document.getElementById("conn-status");
const terminalScreen = document.getElementById("terminal-screen");
const ctrlCBtn = document.getElementById("ctrl-c-btn");
const inboxToggleBtn = document.getElementById("inbox-toggle-btn");
const inboxDrawer = document.getElementById("inbox-drawer");
const inboxCloseBtn = document.getElementById("inbox-close-btn");
const inboxList = document.getElementById("inbox-list");
const inboxCount = document.getElementById("inbox-count");
const logoutBtn = document.getElementById("logout-btn");

const term = new Terminal({
  cursorBlink: true,
  fontFamily: "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
  fontSize: 13,
  theme: {
    background: "#090b10",
    foreground: "#e6ebf5",
  },
});
const fitAddon = new FitAddon();
term.loadAddon(fitAddon);

let termOpened = false;
let ws = null;
let activeBotId = null;

function sendJson(msg) {
  if (ws && ws.readyState === WebSocket.OPEN) {
    ws.send(JSON.stringify(msg));
  }
}

function sendPtyBytes(bytes) {
  if (!ws || ws.readyState !== WebSocket.OPEN || !activeBotId) return;
  const frame = new Uint8Array(1 + bytes.length);
  frame[0] = WS_TAG_PTY_INPUT;
  frame.set(bytes, 1);
  ws.send(frame.buffer);
}

term.onData((data) => {
  sendPtyBytes(encoder.encode(data));
});

term.onResize(({ cols, rows }) => {
  if (activeBotId) {
    sendJson({ type: "pty_resize", bot_id: activeBotId, cols, rows });
  }
});

function ensureTerminalMounted() {
  if (!termOpened) {
    term.open(terminalScreen);
    termOpened = true;
  }
  fitAddon.fit();
}

function renderBots(bots) {
  const prev = activeBotId;
  botSelect.innerHTML = "";
  for (const bot of bots) {
    const opt = document.createElement("option");
    opt.value = bot.id;
    opt.textContent = `${bot.nickname || bot.id} (${bot.state})`;
    botSelect.appendChild(opt);
  }
  if (bots.length > 0) {
    const keep = prev && bots.some((b) => b.id === prev);
    activeBotId = keep ? prev : bots[0].id;
    botSelect.value = activeBotId;
    if (!keep) attachBot(activeBotId);
  }
}

function attachBot(botId) {
  activeBotId = botId;
  sendJson({
    type: "pty_attach",
    bot_id: botId,
    cols: term.cols || 120,
    rows: term.rows || 36,
  });
}

function renderInbox(items) {
  const pending = (items || []).filter((i) => i.status === "pending");
  inboxCount.textContent = String(pending.length);
  inboxList.innerHTML = "";
  if (pending.length === 0) {
    const empty = document.createElement("p");
    empty.className = "muted";
    empty.textContent = "No pending user Inbox items.";
    inboxList.appendChild(empty);
    return;
  }
  for (const item of pending) {
    const card = document.createElement("div");
    card.className = "inbox-card";
    const meta = document.createElement("div");
    meta.className = "inbox-card-meta";
    meta.textContent = `${item.category} · priority ${item.priority}`;
    const body = document.createElement("div");
    body.className = "inbox-card-body";
    body.textContent = item.payload_json;
    const actions = document.createElement("div");
    actions.className = "inbox-card-actions";
    const approve = document.createElement("button");
    approve.className = "approve";
    approve.textContent = "Approve";
    approve.onclick = () => sendJson({ type: "inbox_resolve", item_id: item.id, approved: true });
    const reject = document.createElement("button");
    reject.className = "reject";
    reject.textContent = "Reject";
    reject.onclick = () => sendJson({ type: "inbox_resolve", item_id: item.id, approved: false });
    actions.append(approve, reject);
    card.append(meta, body, actions);
    inboxList.appendChild(card);
  }
}

function openSocket() {
  const proto = location.protocol === "https:" ? "wss:" : "ws:";
  ws = new WebSocket(`${proto}//${location.host}/ws`);
  ws.binaryType = "arraybuffer";
  ws.onopen = () => {
    connStatus.textContent = "Connected";
    sendJson({ type: "list_bots" });
    sendJson({ type: "inbox_list" });
  };
  ws.onclose = () => {
    connStatus.textContent = "Disconnected";
  };
  ws.onmessage = (ev) => {
    if (typeof ev.data === "string") {
      const msg = JSON.parse(ev.data);
      if (msg.type === "bots") renderBots(msg.bots);
      else if (msg.type === "inbox_items" || msg.type === "inbox_updated") {
        renderInbox(msg.items);
        if (msg.type === "inbox_updated" && (msg.items || []).some((i) => i.status === "pending")) {
          inboxDrawer.classList.remove("hidden");
        }
      } else if (msg.type === "bot_state") {
        sendJson({ type: "list_bots" });
      }
      return;
    }
    const bytes = new Uint8Array(ev.data);
    if (bytes.length < 1) return;
    const tag = bytes[0];
    const payload = bytes.subarray(1);
    if (tag === WS_TAG_PTY_SNAPSHOT) {
      term.reset();
      term.write(payload);
    } else if (tag === WS_TAG_PTY_OUTPUT) {
      term.write(payload);
    }
  };
}

async function enterApp() {
  loginView.classList.add("hidden");
  appView.classList.remove("hidden");
  ensureTerminalMounted();
  openSocket();
}

window.addEventListener("resize", () => {
  if (termOpened) fitAddon.fit();
});

loginForm.addEventListener("submit", async (e) => {
  e.preventDefault();
  loginError.classList.add("hidden");
  const resp = await fetch("/_remote/login", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ password: passwordInput.value }),
  });
  if (!resp.ok) {
    loginError.textContent = "Invalid password";
    loginError.classList.remove("hidden");
    return;
  }
  passwordInput.value = "";
  await enterApp();
});

botSelect.addEventListener("change", () => attachBot(botSelect.value));
ctrlCBtn.addEventListener("click", () => sendPtyBytes(new Uint8Array([0x03])));
inboxToggleBtn.addEventListener("click", () => {
  inboxDrawer.classList.toggle("hidden");
  if (termOpened) fitAddon.fit();
});
inboxCloseBtn.addEventListener("click", () => {
  inboxDrawer.classList.add("hidden");
  if (termOpened) fitAddon.fit();
});
logoutBtn.addEventListener("click", async () => {
  await fetch("/_remote/logout", { method: "POST" });
  if (ws) ws.close();
  appView.classList.add("hidden");
  loginView.classList.remove("hidden");
});

fetch("/_remote/status").then((r) => {
  if (r.ok) enterApp();
}).catch(() => {});
