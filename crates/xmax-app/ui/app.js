(() => {
  'use strict';

  const tauri = window.__TAURI__ || null;
  const invoke = tauri && tauri.core ? tauri.core.invoke : null;
  const listen = tauri && tauri.event ? tauri.event.listen : null;

  const $ = (id) => document.getElementById(id);

  const TAIL_SIZE = 40;
  const PAGE_SIZE = 30;
  const MAX_MESSAGES_IN_MEMORY = 100;
  const OVERSCAN_PX = 500;
  const MSG_GAP = 24;
  const LOAD_OLDER_THRESHOLD = 240;
  const FILE_MENU_LIMIT = 8;

  const GATE_SMALL =
    '<svg class="gate-small" viewBox="384 261 256 320" shape-rendering="crispEdges" aria-hidden="true">' +
    '<rect x="384" y="261" width="256" height="320" fill="#EEEEEE"/>' +
    '<rect x="448" y="325" width="128" height="61" fill="#1F1F1F"/>' +
    '<rect x="448" y="386" width="128" height="131" fill="#4B4B4B"/>' +
    '</svg>';

  const FOLDER_ICON =
    '<svg class="icon" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.2" aria-hidden="true">' +
    '<path d="M1.5 4.5h4.2l1.5 1.5h7.3v6.5h-13z"/>' +
    '</svg>';

  const STATUS_LABELS = {
    ready: 'ready',
    running: 'running\u2026',
    error: 'error',
    'no-key': 'add your key in Settings',
    'no-cli': 'Claude Code CLI not found',
    'opencode-no-cli': 'OpenCode CLI not found',
    'opencode-no-auth': 'add OpenCode credentials',
  };

  const IDLE_STATUSES = ['ready', 'no-key', 'no-cli', 'opencode-no-cli', 'opencode-no-auth'];

  const CLI_MISSING_REASON = 'CLI not found \u2014 install in Setup';

  const state = {
    boot: null,
    preferences: null,
    providerStatus: [],
    modelsFetchedAt: null,
    modelsStale: true,
    modelsRefreshing: false,
    sessions: [],
    currentSessionId: null,
    pendingProjectPath: null,
    messages: [],
    firstIndex: 0,
    totalMessages: 0,
    heights: new Map(),
    loadingOlder: false,
    runs: new Map(),
    sessionRuns: new Map(),
    usage: new Map(),
    sending: false,
    selection: { harnessId: 'claude-code', modelId: 'claude-sonnet-4.5' },
    planMode: false,
    attachments: [],
    fileMenu: null,
    git: null,
    gitSeq: 0,
    view: 'agents',
    status: 'ready',
    autoScroll: true,
    savedScrollTop: 0,
    lastPrompt: null,
    openMenu: null,
    menuItems: [],
    menuIndex: -1,
    rendered: { start: 0, end: 0, top: 0, bottom: 0 },
    renderQueued: false,
    suppressScroll: false,
    cliStatus: [],
    cliDetecting: false,
    install: {},
    editingKey: null,
    settingsError: null,
    settingMenu: false,
    confirmCommands: true,
    permissions: new Map(),
    restoredCheckpoints: new Set(),
  };

  let fileMenuTimer = null;
  let mentionTimer = null;

  function nowUnix() {
    return Math.floor(Date.now() / 1000);
  }

  function formatTime(unixSeconds) {
    if (!unixSeconds) return '';
    const date = new Date(unixSeconds * 1000);
    const hours = String(date.getHours()).padStart(2, '0');
    const minutes = String(date.getMinutes()).padStart(2, '0');
    return `${hours}:${minutes}`;
  }

  function formatAge(unixSeconds) {
    if (!unixSeconds) return '';
    const diff = Math.max(0, nowUnix() - unixSeconds);
    if (diff < 60) return 'just now';
    if (diff < 3600) return `${Math.floor(diff / 60)}m ago`;
    if (diff < 86400) return `${Math.floor(diff / 3600)}h ago`;
    return `${Math.floor(diff / 86400)}d ago`;
  }

  function escapeHtml(text) {
    return String(text).replace(/[&<>"']/g, (ch) => {
      switch (ch) {
        case '&': return '&amp;';
        case '<': return '&lt;';
        case '>': return '&gt;';
        case '"': return '&quot;';
        default: return '&#39;';
      }
    });
  }

  function errorText(err) {
    if (typeof err === 'string') return err;
    if (err && typeof err.message === 'string') return err.message;
    return String(err);
  }

  function harnessDisplayName(harnessId) {
    const boot = state.boot;
    if (boot && Array.isArray(boot.harnesses)) {
      const found = boot.harnesses.find((harness) => harness.id === harnessId);
      if (found) return found.display_name;
    }
    return harnessId === 'opencode' ? 'OpenCode' : 'Claude Code';
  }

  function findModel(modelId) {
    const boot = state.boot;
    if (!boot || !Array.isArray(boot.providers)) return null;
    for (const provider of boot.providers) {
      const found = (provider.models || []).find((model) => model.id === modelId);
      if (found) return found;
    }
    return null;
  }

  function enabledProviders() {
    const boot = state.boot;
    const sources = (state.preferences && state.preferences.model_sources) || {};
    if (!boot || !Array.isArray(boot.providers)) return [];
    return boot.providers.filter(
      (provider) => (provider.models || []).length > 0 && Boolean(sources[provider.id])
    );
  }

  function providerStatusFor(providerId) {
    return (state.providerStatus || []).find((status) => status.id === providerId) || null;
  }

  /* Runs (parallel agents: one active run per session) */

  function currentRun() {
    if (!state.currentSessionId) return null;
    const runId = state.sessionRuns.get(state.currentSessionId);
    return runId ? state.runs.get(runId) || null : null;
  }

  function hasActiveRun(sessionId) {
    return Boolean(sessionId) && state.sessionRuns.has(sessionId);
  }

  function isBusy() {
    return Boolean(state.sending || currentRun());
  }

  function hasOlder() {
    return state.firstIndex > 0;
  }

  function hasNewer() {
    return state.firstIndex + state.messages.length < state.totalMessages;
  }

  function mapMessage(message) {
    return {
      id: message.id,
      role: message.role,
      text: message.text,
      harnessId: message.harness_id,
      modelId: message.model_id,
      createdAt: message.created_at,
      toolLines: [],
      permissions: [],
      checkpoint: message.checkpoint || null,
    };
  }

  /* Sidebar */

  function activeProjectPath() {
    if (state.currentSessionId) {
      const summary = state.sessions.find((session) => session.id === state.currentSessionId);
      if (summary && summary.project_path) return summary.project_path;
    }
    return state.pendingProjectPath;
  }

  function collectProjects() {
    const folders = (state.preferences && state.preferences.recent_folders) || [];
    const projects = [];
    const add = (path) => {
      const trimmed = String(path || '').trim();
      if (!trimmed) return;
      if (projects.some((project) => project.path.toLowerCase() === trimmed.toLowerCase())) return;
      const parts = trimmed.split(/[\\/]/).filter(Boolean);
      projects.push({ name: parts[parts.length - 1] || trimmed, path: trimmed });
    };
    folders.forEach(add);
    state.sessions.forEach((session) => add(session.project_path));
    return projects;
  }

  function renderSidebar() {
    const sessionList = $('session-list');
    sessionList.innerHTML = '';
    state.sessions.forEach((session) => {
      const row = document.createElement('button');
      row.type = 'button';
      row.className = 'session-row' + (session.id === state.currentSessionId ? ' active' : '');
      row.dataset.sessionId = session.id;
      row.title = session.title;
      const dot = session.id === state.currentSessionId ? '<span class="session-dot"></span>' : '';
      const runDot = hasActiveRun(session.id)
        ? '<span class="session-run-dot" title="running"></span>'
        : '';
      row.innerHTML = `${dot}${runDot}<span class="session-title">${escapeHtml(session.title)}</span>`;
      row.addEventListener('click', () => openSession(session.id));
      sessionList.appendChild(row);
    });

    const projectList = $('project-list');
    projectList.innerHTML = '';
    const activePath = (activeProjectPath() || '').toLowerCase();
    collectProjects().forEach((project) => {
      const row = document.createElement('button');
      row.type = 'button';
      row.className = 'project-row' + (project.path.toLowerCase() === activePath ? ' active' : '');
      row.dataset.projectPath = project.path;
      row.title = project.path;
      row.innerHTML = `${FOLDER_ICON}<span class="project-name">${escapeHtml(project.name)}</span>`;
      row.addEventListener('click', () => newSession(project.path));
      projectList.appendChild(row);
    });

    renderEmptyState();
  }

  /* Message rendering */

  function renderAssistantBody(text, withCursor) {
    const parts = String(text).split('```');
    let html = '';
    parts.forEach((part, index) => {
      if (index % 2 === 1) {
        const body = part.replace(/^[a-zA-Z0-9_+-]*\n/, '').replace(/\n$/, '');
        html += `<pre class="code-block">${escapeHtml(body)}</pre>`;
        return;
      }
      const lines = part.split('\n');
      lines.forEach((line, lineIndex) => {
        const isLast = index === parts.length - 1 && lineIndex === lines.length - 1;
        if (line === '') {
          if (isLast && withCursor) {
            html += `<div class="msg-line"><span class="cursor"></span></div>`;
            return;
          }
          if (lineIndex === 0 || lineIndex === lines.length - 1) return;
          html += '<div class="msg-line">&nbsp;</div>';
          return;
        }
        const cls = line.trimStart().startsWith('\u2713') ? 'msg-line ok' : 'msg-line';
        const cursor = isLast && withCursor ? '<span class="cursor"></span>' : '';
        html += `<div class="${cls}">${escapeHtml(line)}${cursor}</div>`;
      });
    });
    return html;
  }

  function renderToolLines(toolLines) {
    if (!toolLines || !toolLines.length) return '';
    return toolLines
      .map((line) => {
        if (line.kind === 'denied') {
          return `<div class="msg-denied">! ${escapeHtml(line.name)} \u2014 ${escapeHtml(line.reason)}</div>`;
        }
        const detail = line.detail ? `: ${escapeHtml(line.detail)}` : '';
        return `<div class="msg-tool">\u2192 ${escapeHtml(line.name)}${detail}</div>`;
      })
      .join('');
  }

  function renderDiffLines(diffText) {
    return String(diffText || '')
      .split('\n')
      .map((line) => {
        let cls = 'diff-line';
        if (line.startsWith('+')) cls += ' diff-add';
        else if (line.startsWith('-')) cls += ' diff-del';
        else if (line.startsWith('@@')) cls += ' diff-hunk';
        return `<div class="${cls}">${escapeHtml(line || ' ')}</div>`;
      })
      .join('');
  }

  function renderConfirmRow(perm) {
    const pending = perm.status === 'pending';
    const runActive = state.runs.has(perm.runId);
    const canDecide = pending && (!perm.blocked || !runActive);
    const warnLabel = `\u26A0 ${perm.tool}`;
    const detail = perm.detail
      ? `<span class="confirm-detail">${escapeHtml(perm.detail)}</span>`
      : '';
    const diff = perm.diff ? `<pre class="confirm-diff">${renderDiffLines(perm.diff)}</pre>` : '';
    let statusText = '';
    let statusClass = '';
    if (perm.status === 'approved') {
      statusText = perm.auto ? 'auto-approved' : 'approved';
      statusClass = ' approved';
    } else if (perm.status === 'denied') {
      statusText = 'denied';
      statusClass = ' denied';
    } else if (perm.status === 'expired') {
      statusText = 'expired';
      statusClass = ' expired';
    } else if (perm.blocked && runActive) {
      statusText = 'blocked \u2014 waiting for the run to finish';
    }
    const actions = pending
      ? `<div class="confirm-actions">` +
        `<button type="button" class="btn-secondary confirm-approve" data-request-id="${escapeHtml(perm.requestId)}"${canDecide ? '' : ' disabled'}>Approve</button>` +
        `<button type="button" class="btn-secondary confirm-deny" data-request-id="${escapeHtml(perm.requestId)}"${canDecide ? '' : ' disabled'}>Deny</button>` +
        (statusText ? `<span class="confirm-status">${escapeHtml(statusText)}</span>` : '') +
        `</div>`
      : `<div class="confirm-actions"><span class="confirm-status${statusClass}">${escapeHtml(statusText)}</span></div>`;
    return (
      `<div class="confirm-row ${pending ? 'pending' : escapeHtml(perm.status)}" data-request-id="${escapeHtml(perm.requestId)}">` +
      `<div class="confirm-head"><span class="confirm-warn">${escapeHtml(warnLabel)}</span>${detail}</div>` +
      diff +
      actions +
      `</div>`
    );
  }

  function renderPermissions(perms) {
    if (!perms || !perms.length) return '';
    return perms.map((perm) => renderConfirmRow(perm)).join('');
  }

  function lastUserPromptBefore(index) {
    for (let i = index - 1; i >= 0; i -= 1) {
      if (state.messages[i] && state.messages[i].role === 'user') return state.messages[i].text;
    }
    return null;
  }

  function buildMessageEl(message, index) {
    const el = document.createElement('div');
    if (message.role === 'user') {
      el.className = 'msg msg-user';
      let html =
        `<span class="msg-chevron" aria-hidden="true">\u203A</span>` +
        `<span class="msg-text">${escapeHtml(message.text)}</span>` +
        `<span class="msg-time">${formatTime(message.createdAt)}</span>`;
      if (message.checkpoint) {
        const cp = message.checkpoint;
        const restored = state.restoredCheckpoints.has(cp.commit);
        html +=
          `<div class="checkpoint-row" data-commit="${escapeHtml(cp.commit)}">` +
          `<span class="checkpoint-label">\u21BA checkpoint ${formatTime(cp.created_at)}</span>` +
          `<button type="button" class="link-btn checkpoint-undo" data-commit="${escapeHtml(cp.commit)}"${restored ? ' disabled' : ''}>${restored ? 'restored' : 'undo'}</button>` +
          `</div>`;
      }
      el.innerHTML = html;
      return el;
    }
    if (message.role === 'assistant') {
      el.className = 'msg msg-assistant';
      const harnessName = harnessDisplayName(message.harnessId || state.selection.harnessId);
      el.innerHTML =
        `<div class="msg-head">${GATE_SMALL}<span class="msg-harness">${escapeHtml(harnessName)}</span>` +
        `<span class="msg-time">${formatTime(message.createdAt)}</span></div>` +
        `<div class="msg-body">${renderAssistantBody(message.text || '', false)}${renderToolLines(message.toolLines)}${renderPermissions(message.permissions)}</div>`;
      return el;
    }
    el.className = 'msg msg-system';
    const cls = message.ok ? 'msg-notice' : 'msg-error';
    const mark = message.ok ? '\u2713' : '\u2717';
    el.innerHTML = `<span class="${cls}">${mark} ${escapeHtml(message.text)}</span>`;
    const retryText = message.ok ? null : lastUserPromptBefore(index);
    if (retryText) {
      const retry = document.createElement('button');
      retry.type = 'button';
      retry.className = 'retry-btn';
      retry.textContent = 'retry';
      retry.addEventListener('click', () => sendPrompt(retryText));
      el.appendChild(retry);
    }
    return el;
  }

  /* Virtualized message window */

  function estimateHeight(message) {
    const text = String(message.text || '');
    const lines = Math.max(1, Math.ceil(text.length / 80));
    if (message.role === 'user') {
      const checkpoint = message.checkpoint ? 22 : 0;
      return 28 + Math.min(lines, 6) * 20 + checkpoint + MSG_GAP;
    }
    if (message.role === 'assistant') {
      const tools = message.toolLines ? message.toolLines.length * 20 : 0;
      const perms = message.permissions ? message.permissions.length * 110 : 0;
      return 28 + Math.min(lines, 24) * 20 + tools + perms + MSG_GAP;
    }
    return 24 + MSG_GAP;
  }

  function heightOf(message) {
    const known = state.heights.get(message.id);
    return known !== undefined ? known : estimateHeight(message);
  }

  function windowOffsets() {
    const offsets = new Array(state.messages.length + 1);
    offsets[0] = 0;
    for (let i = 0; i < state.messages.length; i += 1) {
      offsets[i + 1] = offsets[i] + heightOf(state.messages[i]);
    }
    return offsets;
  }

  function pruneHeights() {
    if (state.heights.size <= 400) return;
    const live = new Set(state.messages.map((message) => message.id));
    for (const key of state.heights.keys()) {
      if (state.heights.size <= 300) break;
      if (!live.has(key)) state.heights.delete(key);
    }
  }

  function renderWindow() {
    const chat = $('chat');
    const container = $('messages');
    const messages = state.messages;
    const run = currentRun();
    const hasContent = messages.length > 0 || Boolean(run) || state.totalMessages > 0;
    $('empty-state').classList.toggle('hidden', hasContent);

    const offsets = windowOffsets();
    const total = offsets[messages.length];
    const padTop = Math.max(0, container.offsetTop - chat.offsetTop);
    const viewTop = Math.max(0, chat.scrollTop - padTop);
    const viewBottom = viewTop + chat.clientHeight;

    let start = 0;
    while (start < messages.length && offsets[start + 1] < viewTop - OVERSCAN_PX) start += 1;
    let end = start;
    while (end < messages.length && offsets[end] < viewBottom + OVERSCAN_PX) end += 1;
    if (end === start && start < messages.length) end = start + 1;

    container.innerHTML = '';
    const topSpacer = document.createElement('div');
    topSpacer.className = 'spacer';
    topSpacer.style.height = `${offsets[start]}px`;
    container.appendChild(topSpacer);

    const els = [];
    for (let i = start; i < end; i += 1) {
      const el = buildMessageEl(messages[i], i);
      el.dataset.msgId = messages[i].id;
      container.appendChild(el);
      els.push(el);
    }

    const bottomSpacer = document.createElement('div');
    bottomSpacer.className = 'spacer';
    bottomSpacer.style.height = `${Math.max(0, total - offsets[end])}px`;
    container.appendChild(bottomSpacer);

    let changed = false;
    for (let k = 0; k < els.length; k += 1) {
      const i = start + k;
      const measured = els[k].offsetHeight + MSG_GAP;
      const previous = state.heights.get(messages[i].id);
      if (previous === undefined || Math.abs(previous - measured) > 1) {
        state.heights.set(messages[i].id, measured);
        changed = true;
      }
    }
    pruneHeights();

    let finalOffsets = offsets;
    if (changed) {
      finalOffsets = windowOffsets();
      topSpacer.style.height = `${finalOffsets[start]}px`;
      bottomSpacer.style.height = `${Math.max(0, finalOffsets[messages.length] - finalOffsets[end])}px`;
    }
    state.rendered = {
      start,
      end,
      top: finalOffsets[start],
      bottom: finalOffsets[end],
    };

    if (run && !hasNewer()) renderStreaming();
  }

  function renderStreaming() {
    const run = currentRun();
    let el = $('streaming-msg');
    if (!run) {
      if (el) el.remove();
      return;
    }
    if (!el) {
      el = document.createElement('div');
      el.id = 'streaming-msg';
      el.className = 'msg msg-assistant';
      $('messages').appendChild(el);
    }
    const harnessName = harnessDisplayName(run.harnessId);
    el.innerHTML =
      `<div class="msg-head">${GATE_SMALL}<span class="msg-harness">${escapeHtml(harnessName)}</span></div>` +
      `<div class="msg-body">${renderAssistantBody(run.text, true)}${renderToolLines(run.toolLines)}${renderPermissions(run.permissions)}</div>`;
    if (state.autoScroll) scrollToBottom();
  }

  /* Scrolling */

  function updateJumpLatest() {
    const show = hasNewer() || !state.autoScroll;
    $('jump-latest').classList.toggle('hidden', !show);
  }

  function scrollToBottom() {
    const chat = $('chat');
    if (state.autoScroll) chat.scrollTop = chat.scrollHeight;
    updateJumpLatest();
  }

  function maybeRenderForScroll() {
    if (state.renderQueued) return;
    const chat = $('chat');
    const padTop = Math.max(0, $('messages').offsetTop - chat.offsetTop);
    const viewTop = Math.max(0, chat.scrollTop - padTop);
    const viewBottom = viewTop + chat.clientHeight;
    const rendered = state.rendered;
    if (viewTop < rendered.top - OVERSCAN_PX || viewBottom > rendered.bottom + OVERSCAN_PX) {
      state.renderQueued = true;
      requestAnimationFrame(() => {
        state.renderQueued = false;
        renderWindow();
      });
    }
  }

  function onChatScroll() {
    if (state.suppressScroll) return;
    const chat = $('chat');
    const nearBottom = chat.scrollHeight - chat.scrollTop - chat.clientHeight < 40;
    state.autoScroll = nearBottom;
    updateJumpLatest();
    if (chat.scrollTop < LOAD_OLDER_THRESHOLD && hasOlder() && !state.loadingOlder) {
      loadOlder();
      return;
    }
    maybeRenderForScroll();
  }

  async function loadOlder() {
    if (state.loadingOlder || !state.currentSessionId || !hasOlder()) return;
    state.loadingOlder = true;
    let needMore = false;
    const chat = $('chat');
    const container = $('messages');
    const anchorEl = container.querySelector('.msg');
    const anchorId = anchorEl ? anchorEl.dataset.msgId : null;
    const anchorTop = anchorEl ? anchorEl.getBoundingClientRect().top : 0;
    const before = state.firstIndex;
    try {
      const page = await invoke('load_session_messages', {
        sessionId: state.currentSessionId,
        before,
        limit: PAGE_SIZE,
      });
      if (!page || !Array.isArray(page.messages)) return;
      const mapped = page.messages.map(mapMessage);
      state.firstIndex = page.first_index;
      state.totalMessages = page.total_messages;
      if (mapped.length === 0) return;
      const addedHeight = mapped.reduce((sum, message) => sum + heightOf(message), 0);
      state.messages = mapped.concat(state.messages);
      while (state.messages.length > MAX_MESSAGES_IN_MEMORY) state.messages.pop();
      const anchorIndex = anchorId
        ? state.messages.findIndex((message) => message.id === anchorId)
        : -1;
      state.autoScroll = false;
      state.suppressScroll = true;
      chat.scrollTop += addedHeight;
      renderWindow();
      if (anchorIndex >= 0) {
        const offsets = windowOffsets();
        const padTop = Math.max(0, container.offsetTop - chat.offsetTop);
        const chatTop = chat.getBoundingClientRect().top;
        const desired = padTop + offsets[anchorIndex] - (anchorTop - chatTop);
        chat.scrollTop = Math.max(0, desired);
        renderWindow();
      }
      state.suppressScroll = false;
      updateJumpLatest();
      needMore =
        hasOlder() &&
        state.messages.length < MAX_MESSAGES_IN_MEMORY &&
        chat.scrollHeight <= chat.clientHeight + 40;
    } catch (err) {
      state.suppressScroll = false;
    } finally {
      state.loadingOlder = false;
    }
    if (needMore) loadOlder();
  }

  async function reloadTail() {
    if (!state.currentSessionId) return;
    try {
      const view = await invoke('load_session', {
        sessionId: state.currentSessionId,
        tail: TAIL_SIZE,
      });
      applySessionView(view);
      state.autoScroll = true;
      renderWindow();
      scrollToBottom();
    } catch (err) {
      setStatus('error');
    }
  }

  function applySessionView(view) {
    state.messages = (view.messages || []).map(mapMessage);
    state.firstIndex = view.first_index || 0;
    state.totalMessages = view.total_messages || state.messages.length;
    const lastUser = [...state.messages].reverse().find((message) => message.role === 'user');
    state.lastPrompt = lastUser ? lastUser.text : null;
  }

  /* Chips, menus, pages */

  function renderChips() {
    const model = findModel(state.selection.modelId);
    const modelLabel = model ? model.display_name : state.selection.modelId;
    $('model-chip-label').textContent = modelLabel;
    $('harness-chip-label').textContent = `${harnessDisplayName(state.selection.harnessId)} harness`;
    $('status-model').textContent = `model: ${modelLabel}`;
    $('status-harness').textContent = `${harnessDisplayName(state.selection.harnessId)} harness`;
    const planChip = $('plan-chip');
    planChip.classList.toggle('on', Boolean(state.planMode));
    planChip.setAttribute('aria-pressed', state.planMode ? 'true' : 'false');
    $('plan-chip-label').textContent = state.planMode ? 'plan on' : 'plan';
  }

  function renderEmptyState() {
    const boot = state.boot;
    if (!boot) return;
    const keyState = $('key-state');
    const keyText = $('key-state-text');
    const openSettings = $('open-settings');
    if (state.selection.harnessId === 'opencode') {
      if (!boot.opencode_available) {
        keyText.textContent = 'OpenCode CLI not found. Install it in Settings \u2192 Setup.';
        keyState.classList.remove('hidden');
        openSettings.classList.remove('hidden');
      } else {
        const status = providerStatusFor('opencode');
        if (status && !status.configured) {
          keyText.textContent =
            'No OpenCode credentials found. Run opencode auth login or add a key in Settings.';
          keyState.classList.remove('hidden');
          openSettings.classList.remove('hidden');
        } else {
          keyState.classList.add('hidden');
        }
      }
    } else if (!boot.has_api_key) {
      keyText.textContent = 'No API key configured for Claude Code. Add your key in Settings.';
      keyState.classList.remove('hidden');
      openSettings.classList.remove('hidden');
    } else if (!boot.cli_available) {
      keyText.textContent = 'Claude Code CLI not found. Install it in Settings \u2192 Setup.';
      keyState.classList.remove('hidden');
      openSettings.classList.remove('hidden');
    } else {
      keyState.classList.add('hidden');
    }
    const folder = activeProjectPath();
    const folderEl = $('empty-folder');
    if (folder) {
      folderEl.textContent = `Folder: ${folder}`;
      folderEl.classList.remove('hidden');
    } else {
      folderEl.textContent = '';
      folderEl.classList.add('hidden');
    }
  }

  function harnessAvailable(harnessId) {
    const boot = state.boot;
    if (!boot) return true;
    if (harnessId === 'opencode') return Boolean(boot.opencode_available);
    return Boolean(boot.cli_available);
  }

  function syncCliAvailability() {
    const boot = state.boot;
    if (!boot) return;
    const claude = state.cliStatus.find((cli) => cli.id === 'claude-code');
    const opencode = state.cliStatus.find((cli) => cli.id === 'opencode');
    if (claude) boot.cli_available = Boolean(claude.installed);
    if (opencode) boot.opencode_available = Boolean(opencode.installed);
  }

  function buildStaticRow(label, value, missing) {
    const row = document.createElement('div');
    row.className = 'settings-row';
    row.innerHTML =
      `<span class="label">${escapeHtml(label)}</span>` +
      `<span class="value${missing ? ' missing' : ''}">${escapeHtml(value)}</span>`;
    return row;
  }

  function buildKeyRow(item, isSet) {
    const row = document.createElement('div');
    row.className = 'settings-row';
    row.dataset.providerId = item.providerId;
    const label = document.createElement('span');
    label.className = 'label';
    label.textContent = item.label;
    row.appendChild(label);
    if (state.editingKey === item.providerId) {
      const form = document.createElement('div');
      form.className = 'key-edit';
      const input = document.createElement('input');
      input.type = 'password';
      input.id = 'key-input';
      input.className = 'key-input';
      input.placeholder = 'paste key';
      input.autocomplete = 'off';
      input.spellcheck = false;
      input.setAttribute('aria-label', item.label);
      const save = document.createElement('button');
      save.type = 'button';
      save.className = 'btn-secondary key-save';
      save.textContent = 'Save';
      const cancel = document.createElement('button');
      cancel.type = 'button';
      cancel.className = 'link-btn key-cancel';
      cancel.textContent = 'cancel';
      const submit = () => saveKey(item.providerId, input.value);
      save.addEventListener('click', submit);
      input.addEventListener('keydown', (event) => {
        if (event.key === 'Enter') {
          event.preventDefault();
          submit();
        } else if (event.key === 'Escape') {
          event.preventDefault();
          cancelKeyEdit();
        }
      });
      cancel.addEventListener('click', () => cancelKeyEdit());
      form.appendChild(input);
      form.appendChild(save);
      form.appendChild(cancel);
      row.appendChild(form);
      return row;
    }
    const value = document.createElement('span');
    value.className = 'setting-value';
    const text = document.createElement('span');
    text.className = 'value' + (isSet ? '' : ' missing');
    text.textContent = isSet ? '\u2022\u2022\u2022\u2022\u2022\u2022\u2022\u2022' : 'not set';
    const edit = document.createElement('button');
    edit.type = 'button';
    edit.className = 'link-btn key-edit-btn';
    edit.textContent = 'edit';
    edit.addEventListener('click', () => startKeyEdit(item.providerId));
    value.appendChild(text);
    value.appendChild(edit);
    row.appendChild(value);
    return row;
  }

  function buildConfirmRow() {
    const row = document.createElement('div');
    row.className = 'settings-row';
    row.innerHTML = '<span class="label">Confirm before running commands</span>';
    const toggle = document.createElement('button');
    toggle.type = 'button';
    toggle.id = 'confirm-toggle';
    toggle.className = 'toggle' + (state.confirmCommands ? ' on' : '');
    toggle.setAttribute('role', 'switch');
    toggle.setAttribute('aria-checked', state.confirmCommands ? 'true' : 'false');
    toggle.setAttribute('aria-label', 'Confirm before running commands');
    toggle.innerHTML = '<span class="toggle-knob"></span>';
    toggle.addEventListener('click', () => toggleConfirmCommands(!state.confirmCommands));
    row.appendChild(toggle);
    return row;
  }

  function buildSettingMenu() {
    const menu = document.createElement('div');
    menu.id = 'setting-menu';
    menu.className = 'menu setting-menu';
    menu.setAttribute('role', 'listbox');
    menu.setAttribute('aria-label', 'Default harness');
    ((state.boot && state.boot.harnesses) || []).forEach((harness) => {
      const selected = harness.id === state.selection.harnessId;
      const available = harnessAvailable(harness.id);
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className =
        'menu-item setting-menu-item' + (selected ? ' selected' : '') + (available ? '' : ' disabled');
      btn.setAttribute('role', 'option');
      btn.setAttribute('aria-selected', selected ? 'true' : 'false');
      btn.setAttribute('aria-disabled', available ? 'false' : 'true');
      btn.dataset.harnessId = harness.id;
      btn.disabled = !available;
      btn.innerHTML =
        `<span class="menu-item-name">${escapeHtml(harness.display_name)}</span>` +
        (available ? '' : `<span class="menu-item-reason">${escapeHtml(CLI_MISSING_REASON)}</span>`) +
        `<span class="menu-item-check">${selected ? '\u2713' : ''}</span>`;
      btn.addEventListener('click', (event) => {
        event.stopPropagation();
        state.settingMenu = false;
        if (available) selectHarness(harness.id);
        else renderSettings();
      });
      menu.appendChild(btn);
    });
    return menu;
  }

  function renderSettings() {
    const boot = state.boot;
    const rows = $('settings-rows');
    if (!rows) return;
    rows.innerHTML = '';
    if (!boot) return;

    const harnessRow = document.createElement('div');
    harnessRow.className = 'settings-row';
    const harnessLabel = document.createElement('span');
    harnessLabel.className = 'label';
    harnessLabel.textContent = 'Default harness';
    const wrap = document.createElement('div');
    wrap.className = 'setting-select-wrap';
    const selectBtn = document.createElement('button');
    selectBtn.type = 'button';
    selectBtn.id = 'setting-harness';
    selectBtn.className = 'setting-select';
    selectBtn.setAttribute('aria-haspopup', 'listbox');
    selectBtn.setAttribute('aria-expanded', state.settingMenu ? 'true' : 'false');
    selectBtn.innerHTML =
      `<span>${escapeHtml(harnessDisplayName(state.selection.harnessId))}</span>` +
      `<span class="chevron" aria-hidden="true">\u2304</span>`;
    selectBtn.addEventListener('click', (event) => {
      event.stopPropagation();
      state.settingMenu = !state.settingMenu;
      renderSettings();
    });
    wrap.appendChild(selectBtn);
    if (state.settingMenu) wrap.appendChild(buildSettingMenu());
    harnessRow.appendChild(harnessLabel);
    harnessRow.appendChild(wrap);
    rows.appendChild(harnessRow);

    const missing = Array.isArray(boot.missing_keys) ? boot.missing_keys : [];
    const keyRows = [
      { providerId: 'claude', label: 'Anthropic API key', env: 'ANTHROPIC_API_KEY' },
      { providerId: 'codex', label: 'OpenAI API key', env: 'OPENAI_API_KEY' },
      { providerId: 'antigravity', label: 'Gemini API key', env: 'GEMINI_API_KEY' },
    ];
    keyRows.forEach((item) => {
      rows.appendChild(buildKeyRow(item, !missing.includes(item.env)));
    });

    const opencodeStatus = providerStatusFor('opencode');
    rows.appendChild(
      buildStaticRow(
        'OpenCode',
        opencodeStatus ? opencodeStatus.detail : 'not checked',
        opencodeStatus ? !opencodeStatus.configured : false
      )
    );
    rows.appendChild(buildStaticRow('Theme', 'terminal dark', false));
    rows.appendChild(buildStaticRow('Font', 'monospace', false));
    rows.appendChild(buildConfirmRow());
    rows.appendChild(buildStaticRow('Voice', 'off', false));

    const configError = $('settings-config-error');
    const message = state.settingsError || boot.config_error;
    if (message) {
      configError.textContent = message;
      configError.classList.remove('hidden');
    } else {
      configError.textContent = '';
      configError.classList.add('hidden');
    }
    renderSetup();
  }

  function renderSetup() {
    const container = $('setup-rows');
    if (!container) return;
    container.innerHTML = '';
    const statuses = state.cliStatus.length ? state.cliStatus : [];
    statuses.forEach((cli) => {
      const install = state.install[cli.id] || null;
      const installing = Boolean(install && install.status === 'installing');
      const failed = Boolean(install && install.status === 'failed');
      const row = document.createElement('div');
      row.className = 'setup-row';
      row.dataset.cliId = cli.id;
      const info = document.createElement('div');
      info.className = 'setup-info';
      const name = document.createElement('span');
      name.className = 'setup-name';
      name.textContent = cli.display_name;
      info.appendChild(name);
      const status = document.createElement('span');
      status.className = 'setup-status';
      if (cli.installed) {
        status.innerHTML =
          `<span class="setup-check">\u2713</span>` +
          `<span class="setup-version">${escapeHtml(cli.version || 'installed')}</span>`;
      } else if (installing) {
        status.innerHTML = '<span class="setup-installing">installing\u2026</span>';
      } else {
        status.innerHTML = '<span class="setup-missing">not installed</span>';
      }
      info.appendChild(status);
      row.appendChild(info);

      const action = document.createElement('div');
      action.className = 'setup-action';
      if (installing) {
        const label = document.createElement('span');
        label.className = 'setup-installing';
        label.textContent = 'Installing\u2026';
        action.appendChild(label);
      } else if (!cli.installed) {
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'btn-secondary setup-install';
        btn.textContent = failed ? 'Retry' : 'Install';
        btn.addEventListener('click', () => installCli(cli.id));
        action.appendChild(btn);
      }
      row.appendChild(action);

      if (install && !cli.installed && (install.lines.length || install.error)) {
        const log = document.createElement('pre');
        log.className = 'install-log';
        log.dataset.cliId = cli.id;
        const lines = install.lines.slice(-40);
        log.innerHTML =
          lines.map((line) => `<div class="install-line">${escapeHtml(line)}</div>`).join('') +
          (install.error ? `<div class="install-error">${escapeHtml(install.error)}</div>` : '');
        row.appendChild(log);
      }
      container.appendChild(row);
    });
  }

  function startKeyEdit(providerId) {
    state.editingKey = providerId;
    state.settingsError = null;
    renderSettings();
    const input = $('key-input');
    if (input) input.focus();
  }

  function cancelKeyEdit() {
    state.editingKey = null;
    renderSettings();
  }

  async function saveKey(providerId, rawValue) {
    const value = String(rawValue || '').trim();
    state.settingsError = null;
    try {
      const boot = value
        ? await invoke('set_api_key', { providerId, value })
        : await invoke('clear_api_key', { providerId });
      state.editingKey = null;
      applyBootstrap(boot);
    } catch (err) {
      state.settingsError = errorText(err);
      renderSettings();
    }
  }

  async function toggleConfirmCommands(enabled) {
    try {
      const prefs = await invoke('set_confirm_commands', { enabled });
      applyPreferences(prefs);
    } catch (err) {
      setStatus('error');
    }
  }

  async function detectClis() {
    if (state.cliDetecting) return;
    state.cliDetecting = true;
    try {
      const statuses = await invoke('detect_clis');
      if (Array.isArray(statuses)) {
        state.cliStatus = statuses;
        syncCliAvailability();
        renderSetup();
        renderHarnessPage();
        renderEmptyState();
        if (state.runs.size === 0) setStatus(idleStatus());
      }
    } catch (err) {
      // Keep the PATH-only status from bootstrap.
    } finally {
      state.cliDetecting = false;
    }
  }

  async function installCli(cliId) {
    const existing = state.install[cliId];
    if (existing && existing.status === 'installing') return;
    state.install[cliId] = { status: 'installing', lines: [], error: null };
    renderSetup();
    try {
      await invoke('install_cli', { cliId });
    } catch (err) {
      const entry = state.install[cliId] || { lines: [] };
      state.install[cliId] = {
        status: 'failed',
        lines: entry.lines || [],
        error: errorText(err),
      };
      renderSetup();
    }
  }

  function handleInstallEvent(event) {
    if (!event || !event.cli_id) return;
    const cliId = event.cli_id;
    let entry = state.install[cliId];
    if (!entry) {
      entry = { status: 'installing', lines: [], error: null };
      state.install[cliId] = entry;
    }
    if (event.kind === 'line') {
      if (event.line) {
        entry.lines.push(event.line);
        if (entry.lines.length > 200) entry.lines.shift();
      }
    } else if (event.kind === 'done') {
      entry.status = 'done';
      entry.error = null;
      if (event.status) {
        const index = state.cliStatus.findIndex((cli) => cli.id === cliId);
        if (index >= 0) state.cliStatus[index] = event.status;
        else state.cliStatus.push(event.status);
        syncCliAvailability();
      }
      renderHarnessPage();
      renderEmptyState();
      if (state.runs.size === 0) setStatus(idleStatus());
    } else if (event.kind === 'failed') {
      entry.status = 'failed';
      entry.error = event.error || 'install failed';
    }
    if (state.view === 'settings') renderSetup();
  }

  function renderHarnessPage() {
    const boot = state.boot;
    if (!boot) return;
    const container = $('harness-options');
    container.innerHTML = '';
    (boot.harnesses || []).forEach((harness) => {
      const active = harness.id === state.selection.harnessId;
      const available = harnessAvailable(harness.id);
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'harness-option' + (active ? ' active' : '') + (available ? '' : ' disabled');
      btn.dataset.harnessId = harness.id;
      btn.dataset.available = available ? 'true' : 'false';
      btn.disabled = !available;
      btn.setAttribute('role', 'radio');
      btn.setAttribute('aria-checked', active ? 'true' : 'false');
      btn.setAttribute('aria-disabled', available ? 'false' : 'true');
      const tags = [];
      if (active) tags.push('<span class="harness-tag">active</span>');
      if (harness.is_default) tags.push('<span class="harness-tag">default</span>');
      tags.push(
        available
          ? '<span class="harness-tag">available</span>'
          : `<span class="harness-tag harness-tag-reason">${escapeHtml(CLI_MISSING_REASON)}</span>`
      );
      btn.innerHTML =
        `<span class="radio${active ? ' on' : ''}"></span>` +
        `<span class="harness-text"><span class="harness-name">${escapeHtml(harness.display_name)}</span>` +
        `<span class="harness-desc">${escapeHtml(harness.description)}</span></span>` +
        `<span class="harness-tags">${tags.join('')}</span>`;
      btn.addEventListener('click', () => {
        if (!active && available) selectHarness(harness.id);
      });
      container.appendChild(btn);
    });

    const rows = $('source-rows');
    rows.innerHTML = '';
    const sources = (state.preferences && state.preferences.model_sources) || {};
    (boot.providers || []).forEach((provider) => {
      const on = Boolean(sources[provider.id]);
      const status = providerStatusFor(provider.id);
      const row = document.createElement('div');
      row.className = 'source-row';
      row.dataset.providerId = provider.id;
      row.innerHTML =
        `<span class="source-text"><span class="label">${escapeHtml(provider.display_name)} models</span>` +
        `<span class="source-detail${status && status.configured ? ' ok' : ''}">${escapeHtml(status ? status.detail : '')}</span></span>`;
      const toggle = document.createElement('button');
      toggle.type = 'button';
      toggle.className = 'toggle' + (on ? ' on' : '');
      toggle.setAttribute('role', 'switch');
      toggle.setAttribute('aria-checked', on ? 'true' : 'false');
      toggle.setAttribute('aria-label', `${provider.display_name} models`);
      toggle.innerHTML = '<span class="toggle-knob"></span>';
      toggle.addEventListener('click', () => toggleSource(provider.id, !on));
      row.appendChild(toggle);
      rows.appendChild(row);
    });
  }

  function renderModelsPage() {
    const boot = state.boot;
    if (!boot) return;
    const container = $('models-groups');
    container.innerHTML = '';
    const providers = enabledProviders();
    if (providers.length === 0) {
      const empty = document.createElement('p');
      empty.className = 'models-empty';
      empty.textContent = 'No model sources enabled. Turn one on in Harness.';
      container.appendChild(empty);
    } else {
      providers.forEach((provider) => {
        const group = document.createElement('div');
        group.className = 'models-group';
        group.dataset.providerId = provider.id;
        const head = document.createElement('div');
        head.className = 'models-group-head';
        head.innerHTML = `<span>${escapeHtml(provider.display_name)}</span><span class="models-group-line"></span>`;
        group.appendChild(head);
        provider.models.forEach((model) => {
          const selected = model.id === state.selection.modelId;
          const row = document.createElement('div');
          row.className = 'model-row' + (selected ? ' selected' : '');
          row.dataset.modelId = model.id;
          row.innerHTML =
            `<span class="model-name">${selected ? '<span class="model-dot"></span>' : ''}${escapeHtml(model.display_name)}</span>` +
            `<span class="model-vendor">${escapeHtml(model.vendor)}</span>`;
          group.appendChild(row);
        });
        container.appendChild(group);
      });
    }
    if (state.modelsRefreshing) {
      const note = document.createElement('p');
      note.className = 'models-refreshing';
      note.textContent = 'refreshing models\u2026';
      container.appendChild(note);
    }
    const noteEl = document.querySelector('.models-note');
    if (noteEl) {
      const cacheText = state.modelsFetchedAt
        ? `cached ${formatAge(state.modelsFetchedAt)}`
        : 'built-in fallback list';
      noteEl.textContent = `Models run inside the selected harness. OpenCode list: ${cacheText}.`;
    }
  }

  function closeMenus() {
    state.openMenu = null;
    state.menuItems = [];
    state.menuIndex = -1;
    $('model-menu').classList.add('hidden');
    $('harness-menu').classList.add('hidden');
    $('model-chip').setAttribute('aria-expanded', 'false');
    $('harness-chip').setAttribute('aria-expanded', 'false');
  }

  function positionMenu(menu, anchor) {
    const box = $('prompt-box');
    const maxLeft = Math.max(8, box.clientWidth - menu.offsetWidth - 8);
    const left = Math.min(Math.max(8, anchor.offsetLeft), maxLeft);
    menu.style.left = `${left}px`;
  }

  function highlightMenuItem() {
    state.menuItems.forEach((item, index) => {
      item.el.classList.toggle('active', index === state.menuIndex);
    });
    const current = state.menuItems[state.menuIndex];
    if (current && typeof current.el.scrollIntoView === 'function') {
      current.el.scrollIntoView({ block: 'nearest' });
    }
  }

  function moveMenu(delta) {
    if (!state.menuItems.length) return;
    const count = state.menuItems.length;
    let next = state.menuIndex;
    for (let step = 0; step < count; step += 1) {
      next = (next + delta + count) % count;
      if (!state.menuItems[next].disabled) {
        state.menuIndex = next;
        break;
      }
    }
    highlightMenuItem();
  }

  function activateMenuItem() {
    const item = state.menuItems[state.menuIndex];
    if (!item || item.disabled) return;
    if (item.kind === 'model') selectModel(item.value);
    else selectHarness(item.value);
  }

  function renderModelMenu() {
    const menu = $('model-menu');
    menu.innerHTML = '';
    const items = [];
    const providers = enabledProviders();
    if (providers.length === 0) {
      const empty = document.createElement('div');
      empty.className = 'menu-empty';
      empty.textContent = 'No model sources enabled.';
      menu.appendChild(empty);
    }
    providers.forEach((provider) => {
      const label = document.createElement('div');
      label.className = 'menu-group-label';
      label.textContent = provider.display_name;
      menu.appendChild(label);
      provider.models.forEach((model) => {
        const selected = model.id === state.selection.modelId;
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'menu-item' + (selected ? ' selected' : '');
        btn.setAttribute('role', 'option');
        btn.setAttribute('aria-selected', selected ? 'true' : 'false');
        btn.dataset.modelId = model.id;
        btn.innerHTML =
          `<span class="menu-item-name">${escapeHtml(model.display_name)}</span>` +
          `<span class="menu-item-vendor">${escapeHtml(model.vendor)}</span>` +
          `<span class="menu-item-check">${selected ? '\u2713' : ''}</span>`;
        btn.addEventListener('click', () => selectModel(model.id));
        menu.appendChild(btn);
        items.push({ el: btn, value: model.id, kind: 'model' });
      });
    });
    if (state.modelsRefreshing) {
      const note = document.createElement('div');
      note.className = 'menu-empty';
      note.textContent = 'refreshing models\u2026';
      menu.appendChild(note);
    }
    state.menuItems = items;
    const selectedIndex = items.findIndex((item) => item.value === state.selection.modelId);
    state.menuIndex = selectedIndex >= 0 ? selectedIndex : items.length ? 0 : -1;
    highlightMenuItem();
    menu.classList.remove('hidden');
    positionMenu(menu, $('model-chip'));
  }

  function openModelMenu() {
    if (state.openMenu === 'model') {
      closeMenus();
      return;
    }
    closeMenus();
    state.openMenu = 'model';
    $('model-chip').setAttribute('aria-expanded', 'true');
    renderModelMenu();
    maybeRefreshModels();
  }

  function openHarnessMenu() {
    if (state.openMenu === 'harness') {
      closeMenus();
      return;
    }
    closeMenus();
    const menu = $('harness-menu');
    menu.innerHTML = '';
    const items = [];
    ((state.boot && state.boot.harnesses) || []).forEach((harness) => {
      const selected = harness.id === state.selection.harnessId;
      const available = harnessAvailable(harness.id);
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className =
        'menu-item' + (selected ? ' selected' : '') + (available ? '' : ' disabled');
      btn.setAttribute('role', 'option');
      btn.setAttribute('aria-selected', selected ? 'true' : 'false');
      btn.setAttribute('aria-disabled', available ? 'false' : 'true');
      btn.dataset.harnessId = harness.id;
      btn.disabled = !available;
      btn.innerHTML =
        `<span class="menu-item-name">${escapeHtml(harness.display_name)} harness</span>` +
        (available
          ? `<span class="menu-item-vendor">${escapeHtml(harness.description)}</span>`
          : `<span class="menu-item-reason">${escapeHtml(CLI_MISSING_REASON)}</span>`) +
        `<span class="menu-item-check">${selected ? '\u2713' : ''}</span>`;
      btn.addEventListener('click', () => {
        if (available) selectHarness(harness.id);
      });
      menu.appendChild(btn);
      items.push({ el: btn, value: harness.id, kind: 'harness', disabled: !available });
    });
    state.menuItems = items;
    let selectedIndex = items.findIndex(
      (item) => item.value === state.selection.harnessId && !item.disabled
    );
    if (selectedIndex < 0) selectedIndex = items.findIndex((item) => !item.disabled);
    state.menuIndex = selectedIndex >= 0 ? selectedIndex : items.length ? 0 : -1;
    highlightMenuItem();
    menu.classList.remove('hidden');
    positionMenu(menu, $('harness-chip'));
    state.openMenu = 'harness';
    $('harness-chip').setAttribute('aria-expanded', 'true');
  }

  /* Preferences and selection */

  function applyPreferences(prefs) {
    if (!prefs) return;
    state.preferences = prefs;
    state.selection.harnessId = prefs.harness_id;
    state.selection.modelId = prefs.model_id;
    state.planMode = Boolean(prefs.plan_mode);
    state.confirmCommands = prefs.confirm_commands !== false;
    renderChips();
    renderSidebar();
    renderHarnessPage();
    renderModelsPage();
    renderSettings();
    renderEmptyState();
    if (state.runs.size === 0) setStatus(idleStatus());
  }

  async function selectModel(modelId) {
    closeMenus();
    try {
      const prefs = await invoke('set_model', { modelId });
      applyPreferences(prefs);
    } catch (err) {
      setStatus('error');
    }
  }

  async function selectHarness(harnessId) {
    closeMenus();
    state.settingMenu = false;
    if (!harnessAvailable(harnessId)) {
      renderSettings();
      return;
    }
    try {
      const prefs = await invoke('set_harness', { harnessId });
      applyPreferences(prefs);
    } catch (err) {
      setStatus('error');
    }
  }

  async function ensureSelectionValid() {
    const current = findModel(state.selection.modelId);
    const sources = (state.preferences && state.preferences.model_sources) || {};
    if (current && sources[current.provider_id]) return;
    const providers = enabledProviders();
    const first = providers.length ? providers[0].models[0] : null;
    if (!first) return;
    try {
      const prefs = await invoke('set_model', { modelId: first.id });
      applyPreferences(prefs);
    } catch (err) {
      // Keep the current selection if the switch fails.
    }
  }

  async function toggleSource(providerId, enabled) {
    try {
      const prefs = await invoke('set_model_source', { providerId, enabled });
      applyPreferences(prefs);
      await ensureSelectionValid();
    } catch (err) {
      setStatus('error');
    }
  }

  async function togglePlanMode() {
    try {
      const prefs = await invoke('set_plan_mode', { enabled: !state.planMode });
      applyPreferences(prefs);
    } catch (err) {
      setStatus('error');
    }
  }

  async function maybeRefreshModels(force) {
    if (state.modelsRefreshing) return;
    if (!force && !state.modelsStale && state.modelsFetchedAt) return;
    state.modelsRefreshing = true;
    if (state.openMenu === 'model') renderModelMenu();
    if (state.view === 'models') renderModelsPage();
    try {
      const result = await invoke('refresh_models');
      if (result && Array.isArray(result.providers)) {
        state.boot.providers = result.providers;
        if (Array.isArray(result.statuses)) state.providerStatus = result.statuses;
        state.modelsFetchedAt = result.fetched_at || null;
        state.modelsStale = false;
        if (Array.isArray(result.errors) && result.errors.length) {
          console.warn('model refresh errors:', result.errors.join('; '));
        }
      }
    } catch (err) {
      // Keep the fallback list when the refresh fails.
    } finally {
      state.modelsRefreshing = false;
      renderChips();
      renderHarnessPage();
      renderModelsPage();
      renderSettings();
      renderEmptyState();
      if (state.openMenu === 'model') renderModelMenu();
      if (state.runs.size === 0 && IDLE_STATUSES.includes(state.status)) {
        setStatus(idleStatus());
      }
    }
  }

  async function openFolder() {
    const dialog = tauri && tauri.dialog;
    if (!dialog || typeof dialog.open !== 'function') {
      setStatus('error');
      return;
    }
    try {
      const selected = await dialog.open({
        directory: true,
        multiple: false,
        title: 'Open folder',
      });
      const path = Array.isArray(selected) ? selected[0] : selected;
      if (!path) return;
      const prefs = await invoke('add_recent_folder', { path });
      applyPreferences(prefs);
      newSession(path);
    } catch (err) {
      setStatus('error');
    }
  }

  /* Git status and diff */

  async function refreshGit() {
    const project = activeProjectPath();
    const section = $('git-section');
    if (!project) {
      state.git = null;
      section.classList.add('hidden');
      return;
    }
    const seq = ++state.gitSeq;
    try {
      const status = await invoke('git_status', { projectPath: project });
      if (seq !== state.gitSeq) return;
      state.git = status;
      renderGit();
    } catch (err) {
      if (seq !== state.gitSeq) return;
      state.git = null;
      section.classList.add('hidden');
    }
  }

  function renderGit() {
    const section = $('git-section');
    const status = state.git;
    if (!status || !status.is_repo) {
      section.classList.add('hidden');
      return;
    }
    section.classList.remove('hidden');
    const branch = $('git-branch');
    const bits = [`<span class="git-branch-name">${escapeHtml(status.branch || 'detached')}</span>`];
    if (status.ahead) bits.push(`<span class="git-ahead">\u2191${status.ahead}</span>`);
    if (status.behind) bits.push(`<span class="git-behind">\u2193${status.behind}</span>`);
    bits.push(`<span class="git-count">${status.files.length}${status.files.length >= 200 ? '+' : ''}</span>`);
    branch.innerHTML = bits.join('');
    const list = $('git-files');
    list.innerHTML = '';
    if (!status.files.length) {
      const clean = document.createElement('div');
      clean.className = 'git-clean';
      clean.textContent = 'clean';
      list.appendChild(clean);
      return;
    }
    status.files.forEach((file) => {
      const row = document.createElement('button');
      row.type = 'button';
      row.className = 'git-file';
      row.dataset.path = file.path;
      row.title = file.path;
      row.innerHTML =
        `<span class="git-status git-status-${escapeHtml(file.status)}">${escapeHtml(file.status)}</span>` +
        `<span class="git-path">${escapeHtml(file.path)}</span>`;
      row.addEventListener('click', () => openDiff(file.path, file.staged && !file.unstaged));
      list.appendChild(row);
    });
  }

  async function openDiff(path, staged) {
    const project = activeProjectPath();
    if (!project) return;
    const modal = $('diff-modal');
    $('diff-title').textContent = path;
    $('diff-stats').textContent = '';
    $('diff-body').textContent = 'loading\u2026';
    modal.classList.remove('hidden');
    try {
      const result = await invoke('git_diff', {
        projectPath: project,
        file: path,
        staged: Boolean(staged),
      });
      if (result.error) {
        $('diff-body').textContent = result.error;
        return;
      }
      $('diff-stats').textContent = `+${result.additions} \u2212${result.deletions}${result.truncated ? ' (truncated)' : ''}`;
      renderDiff(result.diff);
    } catch (err) {
      $('diff-body').textContent = errorText(err);
    }
  }

  function renderDiff(diffText) {
    const body = $('diff-body');
    body.innerHTML = '';
    const lines = String(diffText || '').split('\n');
    lines.forEach((line) => {
      const div = document.createElement('div');
      let cls = 'diff-line';
      if (line.startsWith('+++') || line.startsWith('---')) cls += ' diff-meta';
      else if (line.startsWith('@@')) cls += ' diff-hunk';
      else if (line.startsWith('+')) cls += ' diff-add';
      else if (line.startsWith('-')) cls += ' diff-del';
      div.className = cls;
      div.textContent = line || ' ';
      body.appendChild(div);
    });
  }

  function closeDiff() {
    $('diff-modal').classList.add('hidden');
  }

  /* @file mentions */

  function detectMentionQuery(input) {
    const value = input.value;
    const caret = input.selectionStart;
    if (caret == null) return null;
    let start = caret - 1;
    while (start >= 0 && !/\s/.test(value[start]) && value[start] !== '(') start -= 1;
    const tokenStart = start + 1;
    if (value[tokenStart] !== '@') return null;
    const query = value.slice(tokenStart + 1, caret);
    if (/\s/.test(query)) return null;
    return { start: tokenStart, end: caret, query };
  }

  function closeFileMenu() {
    state.fileMenu = null;
    $('file-menu').classList.add('hidden');
  }

  function renderFileMenu() {
    const menu = $('file-menu');
    menu.innerHTML = '';
    const fileMenu = state.fileMenu;
    if (!fileMenu || !fileMenu.open) {
      menu.classList.add('hidden');
      return;
    }
    if (!fileMenu.items.length) {
      const empty = document.createElement('div');
      empty.className = 'menu-empty';
      empty.textContent = fileMenu.query ? 'no matching files' : 'no files to mention';
      menu.appendChild(empty);
    }
    fileMenu.items.forEach((file, index) => {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'menu-item file-item' + (index === fileMenu.index ? ' active' : '');
      btn.setAttribute('role', 'option');
      btn.dataset.path = file.relative;
      btn.innerHTML = `<span class="menu-item-name">${escapeHtml(file.relative)}</span>`;
      btn.addEventListener('mousedown', (event) => {
        event.preventDefault();
        applyFileMention(file.relative);
      });
      menu.appendChild(btn);
    });
    menu.classList.remove('hidden');
    positionMenu(menu, $('prompt-box'));
  }

  function scheduleFileMenu() {
    clearTimeout(fileMenuTimer);
    const input = $('prompt-input');
    const mention = detectMentionQuery(input);
    if (!mention) {
      closeFileMenu();
      return;
    }
    if (
      state.fileMenu &&
      state.fileMenu.open &&
      (state.fileMenu.start !== mention.start || state.fileMenu.query !== mention.query)
    ) {
      closeFileMenu();
    }
    fileMenuTimer = setTimeout(async () => {
      const project = activeProjectPath();
      if (!project) {
        closeFileMenu();
        return;
      }
      try {
        const files = await invoke('list_project_files', {
          projectPath: project,
          query: mention.query,
          limit: FILE_MENU_LIMIT,
        });
        const current = detectMentionQuery($('prompt-input'));
        if (!current || current.start !== mention.start) return;
        state.fileMenu = {
          open: true,
          start: mention.start,
          end: mention.end,
          query: mention.query,
          items: Array.isArray(files) ? files : [],
          index: 0,
        };
        renderFileMenu();
      } catch (err) {
        closeFileMenu();
      }
    }, 120);
  }

  function moveFileMenu(delta) {
    const fileMenu = state.fileMenu;
    if (!fileMenu || !fileMenu.items.length) return;
    fileMenu.index = (fileMenu.index + delta + fileMenu.items.length) % fileMenu.items.length;
    renderFileMenu();
  }

  function applySelectedFileMention() {
    const fileMenu = state.fileMenu;
    if (!fileMenu || !fileMenu.items.length) {
      closeFileMenu();
      return;
    }
    applyFileMention(fileMenu.items[fileMenu.index].relative);
  }

  function applyFileMention(relative) {
    const fileMenu = state.fileMenu;
    const input = $('prompt-input');
    if (!fileMenu) return;
    const value = input.value;
    const insert = `@${relative} `;
    input.value = value.slice(0, fileMenu.start) + insert + value.slice(fileMenu.end);
    const caret = fileMenu.start + insert.length;
    input.setSelectionRange(caret, caret);
    closeFileMenu();
    autoGrow();
    scheduleMentionPreview();
    input.focus();
  }

  function scheduleMentionPreview() {
    clearTimeout(mentionTimer);
    mentionTimer = setTimeout(async () => {
      const input = $('prompt-input');
      const text = input.value;
      const project = activeProjectPath();
      if (!text.includes('@') || !project) {
        state.attachments = [];
        renderAttachments();
        return;
      }
      try {
        const mentions = await invoke('resolve_mentions', { projectPath: project, text });
        state.attachments = Array.isArray(mentions) ? mentions : [];
        renderAttachments();
      } catch (err) {
        state.attachments = [];
        renderAttachments();
      }
    }, 180);
  }

  function renderAttachments() {
    const container = $('attachments');
    container.innerHTML = '';
    if (!state.attachments.length) {
      container.classList.add('hidden');
      return;
    }
    container.classList.remove('hidden');
    state.attachments.forEach((mention) => {
      const chip = document.createElement('span');
      chip.className = 'attachment-chip' + (mention.exists ? '' : ' missing');
      chip.dataset.path = mention.relative;
      chip.title = mention.exists
        ? mention.absolute
        : 'file not found, gitignored or inside a build folder';
      chip.textContent = `@${mention.relative}`;
      container.appendChild(chip);
    });
  }

  /* Status */

  function idleStatus() {
    const boot = state.boot;
    if (!boot) return 'ready';
    if (state.selection.harnessId === 'opencode') {
      if (!boot.opencode_available) return 'opencode-no-cli';
      const status = providerStatusFor('opencode');
      if (status && !status.configured) return 'opencode-no-auth';
      return 'ready';
    }
    if (!boot.has_api_key) return 'no-key';
    if (!boot.cli_available) return 'no-cli';
    return 'ready';
  }

  function setStatus(status, label) {
    state.status = status;
    const dot = $('status-dot');
    const dotClass =
      status === 'no-key' || status === 'opencode-no-auth'
        ? 'warn'
        : status === 'no-cli' || status === 'opencode-no-cli'
          ? 'error'
          : status;
    dot.className = `status-dot ${dotClass}`;
    $('status-text').textContent = label || STATUS_LABELS[status] || status;
  }

  function refreshStatus() {
    const active = state.runs.size;
    if (active > 0) {
      setStatus('running', active > 1 ? `running\u2026 (${active})` : 'running\u2026');
    } else {
      setStatus(idleStatus());
    }
  }

  function formatTokens(value) {
    if (value == null) return null;
    if (value >= 1000000) return `${(value / 1000000).toFixed(1)}M`;
    if (value >= 1000) return `${(value / 1000).toFixed(1)}k`;
    return String(value);
  }

  function formatCost(value) {
    if (value == null) return null;
    return `$${Number(value).toFixed(4)}`;
  }

  function renderUsage() {
    const el = $('status-usage');
    const usage = state.currentSessionId ? state.usage.get(state.currentSessionId) : null;
    if (!usage) {
      el.textContent = '';
      el.classList.add('hidden');
      return;
    }
    const parts = [];
    const input = formatTokens(usage.input);
    const output = formatTokens(usage.output);
    if (input != null) parts.push(`${input} in`);
    if (output != null) parts.push(`${output} out`);
    const cost = formatCost(usage.costUsd);
    if (cost != null) parts.push(cost);
    if (!parts.length) {
      el.textContent = '';
      el.classList.add('hidden');
      return;
    }
    el.textContent = parts.join(' \u00B7 ');
    el.classList.remove('hidden');
  }

  function updateSendButton() {
    const button = $('send-btn');
    if (currentRun()) {
      button.textContent = '\u25A0';
      button.classList.add('stop');
      button.setAttribute('aria-label', 'Stop');
    } else {
      button.textContent = '\u2191';
      button.classList.remove('stop');
      button.setAttribute('aria-label', 'Send');
    }
  }

  /* Data flow */

  function upsertSessionSummary(summary) {
    if (!summary) return;
    const index = state.sessions.findIndex((session) => session.id === summary.id);
    if (index >= 0) state.sessions.splice(index, 1);
    state.sessions.unshift(summary);
    state.sessions.sort((a, b) => b.updated_at - a.updated_at);
  }

  function applyBootstrap(boot) {
    state.boot = boot;
    state.preferences = boot.preferences || {
      harness_id: 'claude-code',
      model_id: 'claude-sonnet-4.5',
      model_sources: { claude: true, opencode: false, codex: false, antigravity: false },
      recent_folders: [],
      plan_mode: false,
      confirm_commands: true,
    };
    state.selection.harnessId = state.preferences.harness_id;
    state.selection.modelId = state.preferences.model_id;
    state.planMode = Boolean(state.preferences.plan_mode);
    state.confirmCommands = state.preferences.confirm_commands !== false;
    state.providerStatus = Array.isArray(boot.provider_status) ? boot.provider_status : [];
    state.modelsFetchedAt = boot.models_fetched_at || null;
    state.modelsStale = boot.models_stale !== false;
    state.sessions = Array.isArray(boot.sessions) ? boot.sessions.slice() : [];
    state.cliStatus = Array.isArray(boot.cli_status) ? boot.cli_status.slice() : [];
    $('version').textContent = `v${boot.version}`;
    renderSidebar();
    renderChips();
    renderHarnessPage();
    renderModelsPage();
    renderSettings();
    renderEmptyState();
    if (state.runs.size === 0) setStatus(idleStatus());
  }

  async function refreshConfig() {
    try {
      const boot = await invoke('reload_config');
      applyBootstrap(boot);
    } catch (err) {
      setStatus('error');
    }
  }

  async function openSession(sessionId) {
    try {
      const view = await invoke('load_session', { sessionId, tail: TAIL_SIZE });
      state.currentSessionId = view.id;
      state.pendingProjectPath = null;
      state.heights.clear();
      applySessionView(view);
      state.autoScroll = true;
      renderSidebar();
      renderWindow();
      scrollToBottom();
      setView('agents');
      focusPrompt();
      renderUsage();
      refreshStatus();
      refreshGit();
    } catch (err) {
      state.messages.push({
        id: `tmp-${Date.now()}-err`,
        role: 'system',
        text: errorText(err),
        createdAt: nowUnix(),
        toolLines: [],
      });
      renderWindow();
      setStatus('error');
    }
  }

  function newSession(projectPath) {
    state.currentSessionId = null;
    state.pendingProjectPath = projectPath || null;
    state.messages = [];
    state.firstIndex = 0;
    state.totalMessages = 0;
    state.heights.clear();
    state.lastPrompt = null;
    state.autoScroll = true;
    renderSidebar();
    renderWindow();
    setView('agents');
    focusPrompt();
    renderUsage();
    refreshStatus();
    refreshGit();
  }

  function setView(view) {
    if (state.view === 'agents' && view !== 'agents') {
      state.savedScrollTop = $('chat').scrollTop;
    }
    state.view = view;
    closeMenus();
    closeFileMenu();
    $('view-agents').classList.toggle('active', view === 'agents');
    $('view-harness').classList.toggle('active', view === 'harness');
    $('view-models').classList.toggle('active', view === 'models');
    $('view-settings').classList.toggle('active', view === 'settings');
    $('tab-agents').classList.toggle('active', view !== 'settings');
    $('tab-settings').classList.toggle('active', view === 'settings');
    if (view === 'harness') {
      renderHarnessPage();
      maybeRefreshModels();
    }
    if (view === 'models') {
      renderModelsPage();
      maybeRefreshModels();
    }
    if (view === 'settings') openSettingsView();
    if (view === 'agents') {
      if (!state.autoScroll) $('chat').scrollTop = state.savedScrollTop;
      renderWindow();
      scrollToBottom();
    }
  }

  async function openSettingsView() {
    state.settingMenu = false;
    state.editingKey = null;
    state.settingsError = null;
    await refreshConfig();
    await detectClis();
  }

  function trimWindowFront() {
    while (state.messages.length > MAX_MESSAGES_IN_MEMORY) {
      state.messages.shift();
      state.firstIndex += 1;
    }
  }

  async function sendPrompt(rawText) {
    const text = String(rawText || '').trim();
    if (!text || state.sending || hasActiveRun(state.currentSessionId)) return;
    if (!invoke) {
      setStatus('error');
      return;
    }
    state.lastPrompt = text;
    state.sending = true;
    state.autoScroll = true;
    if (hasNewer() && state.currentSessionId) {
      try {
        const view = await invoke('load_session', {
          sessionId: state.currentSessionId,
          tail: TAIL_SIZE,
        });
        applySessionView(view);
      } catch (err) {
        // Keep the current window if the tail cannot be reloaded.
      }
    }
    const optimistic = {
      id: `tmp-${Date.now()}`,
      role: 'user',
      text,
      createdAt: nowUnix(),
      toolLines: [],
      permissions: [],
      checkpoint: null,
    };
    state.messages.push(optimistic);
    state.totalMessages = state.firstIndex + state.messages.length;
    trimWindowFront();
    renderWindow();
    scrollToBottom();
    clearInput();
    updateSendButton();
    refreshStatus();
    try {
      const result = await invoke('send_prompt', {
        sessionId: state.currentSessionId,
        text,
        harnessId: state.selection.harnessId,
        modelId: state.selection.modelId,
        projectPath: state.pendingProjectPath || null,
        planMode: state.planMode,
      });
      state.sending = false;
      state.currentSessionId = result.session.id;
      state.pendingProjectPath = null;
      const tempId = optimistic.id;
      optimistic.id = result.user_message.id;
      const known = state.heights.get(tempId);
      if (known !== undefined) {
        state.heights.delete(tempId);
        state.heights.set(optimistic.id, known);
      }
      optimistic.createdAt = result.user_message.created_at;
      optimistic.checkpoint = result.user_message.checkpoint || null;
      const run = {
        runId: result.run_id,
        sessionId: result.session.id,
        harnessId: state.selection.harnessId,
        modelId: state.selection.modelId,
        text: '',
        toolLines: [],
        permissions: [],
      };
      state.runs.set(run.runId, run);
      state.sessionRuns.set(run.sessionId, run.runId);
      upsertSessionSummary(result.session);
      renderSidebar();
      renderWindow();
      scrollToBottom();
      updateSendButton();
      refreshStatus();
      refreshGit();
    } catch (err) {
      state.sending = false;
      state.messages.push({
        id: `tmp-${Date.now()}-err`,
        role: 'system',
        text: errorText(err),
        createdAt: nowUnix(),
        toolLines: [],
      });
      state.totalMessages = state.firstIndex + state.messages.length;
      trimWindowFront();
      renderWindow();
      scrollToBottom();
      updateSendButton();
      if (state.runs.size > 0) refreshStatus();
      else setStatus('error');
      focusPrompt();
    }
  }

  async function cancelRun() {
    const run = currentRun();
    if (!run) return;
    try {
      await invoke('cancel_run', { runId: run.runId });
    } catch (err) {
      // The run may have finished between the key press and this call.
    }
  }

  function handleStreamEvent(event) {
    if (!event || !event.run_id) return;
    if (event.type === 'permission_resolved') {
      const perm = state.permissions.get(event.request_id);
      if (perm) {
        perm.status = event.expired ? 'expired' : event.approved ? 'approved' : 'denied';
        perm.auto = Boolean(event.auto);
        if (perm.sessionId === state.currentSessionId) {
          if (state.runs.has(event.run_id)) renderStreaming();
          else renderWindow();
        }
      }
      return;
    }
    const run = state.runs.get(event.run_id);
    if (!run) return;
    const isCurrent = run.sessionId === state.currentSessionId;
    switch (event.type) {
      case 'started':
      case 'session_started':
        break;
      case 'text_delta':
        run.text += event.text || '';
        if (isCurrent) renderStreaming();
        break;
      case 'tool_call':
        run.toolLines.push({ kind: 'call', name: event.name, detail: event.detail });
        if (isCurrent) renderStreaming();
        break;
      case 'tool_denied':
        run.toolLines.push({ kind: 'denied', name: event.name, reason: event.reason });
        if (isCurrent) renderStreaming();
        break;
      case 'permission_request': {
        const perm = {
          requestId: event.request_id,
          runId: event.run_id,
          sessionId: run.sessionId,
          tool: event.tool || 'tool',
          detail: event.detail || '',
          input: event.input,
          diff: event.diff || null,
          blocked: Boolean(event.blocked),
          autoApproved: Boolean(event.auto_approved),
          status: event.auto_approved ? 'approved' : 'pending',
          auto: Boolean(event.auto_approved),
        };
        state.permissions.set(perm.requestId, perm);
        run.permissions.push(perm);
        if (isCurrent) renderStreaming();
        break;
      }
      case 'usage': {
        state.usage.set(run.sessionId, {
          input: event.input_tokens,
          output: event.output_tokens,
          cacheRead: event.cache_read_tokens,
          cacheWrite: event.cache_write_tokens,
          costUsd: event.cost_usd,
        });
        if (isCurrent) renderUsage();
        break;
      }
      case 'finished': {
        const text = event.full_text && event.full_text.trim() ? event.full_text : run.text;
        if (event.cost_usd != null) {
          const existing = state.usage.get(run.sessionId) || {
            input: null,
            output: null,
            costUsd: null,
          };
          state.usage.set(run.sessionId, { ...existing, costUsd: event.cost_usd });
        }
        state.runs.delete(run.runId);
        state.sessionRuns.delete(run.sessionId);
        if (isCurrent) {
          if (hasNewer()) {
            state.totalMessages += 1;
          } else {
            state.messages.push({
              id: `tmp-${Date.now()}-a`,
              role: 'assistant',
              text,
              harnessId: run.harnessId,
              modelId: run.modelId,
              createdAt: nowUnix(),
              toolLines: run.toolLines,
              permissions: run.permissions,
            });
            state.totalMessages = state.firstIndex + state.messages.length;
            trimWindowFront();
          }
          renderWindow();
          scrollToBottom();
          renderUsage();
          focusPrompt();
        }
        renderSidebar();
        updateSendButton();
        refreshStatus();
        if (isCurrent) refreshGit();
        break;
      }
      case 'failed': {
        const partial = run.text.trim();
        state.runs.delete(run.runId);
        state.sessionRuns.delete(run.sessionId);
        if (isCurrent) {
          if (hasNewer()) {
            state.totalMessages += partial ? 2 : 1;
          } else {
            if (partial) {
              state.messages.push({
                id: `tmp-${Date.now()}-a`,
                role: 'assistant',
                text: run.text,
                harnessId: run.harnessId,
                modelId: run.modelId,
                createdAt: nowUnix(),
                toolLines: run.toolLines,
                permissions: run.permissions,
              });
            }
            state.messages.push({
              id: `tmp-${Date.now()}-e`,
              role: 'system',
              text: event.message || 'Run failed',
              createdAt: nowUnix(),
              toolLines: [],
            });
            state.totalMessages = state.firstIndex + state.messages.length;
            trimWindowFront();
          }
          renderWindow();
          scrollToBottom();
          focusPrompt();
        }
        renderSidebar();
        updateSendButton();
        const cancelled = /cancelled/i.test(event.message || '');
        if (state.runs.size > 0 || cancelled) refreshStatus();
        else setStatus('error');
        if (isCurrent) refreshGit();
        break;
      }
      default:
        break;
    }
  }

  function handleRunStarted(payload) {
    if (!payload || !payload.run_id) return;
    if (state.runs.has(payload.run_id)) return;
    const run = {
      runId: payload.run_id,
      sessionId: payload.session_id,
      harnessId: payload.harness_id,
      modelId: payload.model_id,
      text: '',
      toolLines: [],
      permissions: [],
    };
    state.runs.set(run.runId, run);
    state.sessionRuns.set(run.sessionId, run.runId);
    if (run.sessionId === state.currentSessionId) {
      state.autoScroll = true;
      renderWindow();
      scrollToBottom();
    }
    renderSidebar();
    updateSendButton();
    refreshStatus();
  }

  async function resolvePermission(requestId, approved) {
    const perm = state.permissions.get(requestId);
    if (!perm || perm.status !== 'pending') return;
    try {
      await invoke('resolve_permission', { requestId, approved });
    } catch (err) {
      perm.status = 'expired';
      if (state.runs.has(perm.runId)) renderStreaming();
      else renderWindow();
    }
  }

  async function undoCheckpoint(commit) {
    const project = activeProjectPath();
    if (!project) return;
    try {
      const report = await invoke('undo_checkpoint', { projectPath: project, commit });
      state.restoredCheckpoints.add(commit);
      state.messages.push({
        id: `tmp-${Date.now()}-undo`,
        role: 'system',
        text: `Restored to checkpoint (${report.restored} files restored, ${report.removed} removed)`,
        createdAt: nowUnix(),
        toolLines: [],
        permissions: [],
        ok: true,
      });
      state.totalMessages = state.firstIndex + state.messages.length;
      trimWindowFront();
      renderWindow();
      scrollToBottom();
      refreshGit();
    } catch (err) {
      state.messages.push({
        id: `tmp-${Date.now()}-undo-err`,
        role: 'system',
        text: `Undo failed: ${errorText(err)}`,
        createdAt: nowUnix(),
        toolLines: [],
        permissions: [],
      });
      state.totalMessages = state.firstIndex + state.messages.length;
      trimWindowFront();
      renderWindow();
      scrollToBottom();
    }
  }

  function handleSessionUpdated(summary) {
    upsertSessionSummary(summary);
    renderSidebar();
    if (summary && summary.id === state.currentSessionId) refreshGit();
  }

  /* Input */

  function autoGrow() {
    const input = $('prompt-input');
    input.style.height = 'auto';
    const maxHeight = 176;
    input.style.height = `${Math.min(input.scrollHeight, maxHeight)}px`;
  }

  function clearInput() {
    const input = $('prompt-input');
    input.value = '';
    autoGrow();
    state.attachments = [];
    renderAttachments();
    closeFileMenu();
  }

  function focusPrompt() {
    const input = $('prompt-input');
    if (state.view === 'agents') input.focus();
  }

  function bindEvents() {
    $('new-session').addEventListener('click', () => newSession(null));
    $('sidebar-settings').addEventListener('click', () => setView('settings'));
    $('tab-agents').addEventListener('click', () => setView('harness'));
    $('tab-settings').addEventListener('click', () => setView('settings'));
    $('open-settings').addEventListener('click', () => setView('settings'));
    $('open-models').addEventListener('click', () => setView('models'));
    $('back-to-harness').addEventListener('click', () => setView('harness'));
    $('open-folder').addEventListener('click', () => openFolder());
    $('plan-chip').addEventListener('click', () => togglePlanMode());
    $('git-refresh').addEventListener('click', () => refreshGit());
    $('refresh-models').addEventListener('click', () => maybeRefreshModels(true));
    $('diff-close').addEventListener('click', () => closeDiff());
    $('diff-modal').addEventListener('mousedown', (event) => {
      if (event.target === $('diff-modal')) closeDiff();
    });

    $('model-chip').addEventListener('click', () => openModelMenu());
    $('harness-chip').addEventListener('click', () => openHarnessMenu());

    $('messages').addEventListener('click', (event) => {
      const target = event.target instanceof Element ? event.target : null;
      if (!target) return;
      const decision = target.closest('.confirm-approve, .confirm-deny');
      if (decision && !decision.disabled) {
        const requestId = decision.dataset.requestId;
        if (requestId) resolvePermission(requestId, decision.classList.contains('confirm-approve'));
        return;
      }
      const undo = target.closest('.checkpoint-undo');
      if (undo && !undo.disabled && undo.dataset.commit) {
        undoCheckpoint(undo.dataset.commit);
      }
    });

    $('send-btn').addEventListener('click', () => {
      if (currentRun()) cancelRun();
      else sendPrompt($('prompt-input').value);
    });

    const input = $('prompt-input');
    input.addEventListener('input', () => {
      autoGrow();
      scheduleFileMenu();
      scheduleMentionPreview();
    });
    input.addEventListener('keydown', (event) => {
      if (state.fileMenu && state.fileMenu.open) {
        if (event.key === 'ArrowDown') {
          event.preventDefault();
          moveFileMenu(1);
          return;
        }
        if (event.key === 'ArrowUp') {
          event.preventDefault();
          moveFileMenu(-1);
          return;
        }
        if (event.key === 'Enter' || event.key === 'Tab') {
          event.preventDefault();
          applySelectedFileMention();
          return;
        }
        if (event.key === 'Escape') {
          event.preventDefault();
          closeFileMenu();
          return;
        }
      }
      if (event.key === 'Enter' && !event.shiftKey && !event.isComposing) {
        event.preventDefault();
        sendPrompt(input.value);
      }
    });

    document.addEventListener('mousedown', (event) => {
      const target = event.target;
      if (!(target instanceof Element)) return;
      if (state.openMenu) {
        if (
          !target.closest('.menu') &&
          !target.closest('#model-chip') &&
          !target.closest('#harness-chip')
        ) {
          closeMenus();
        }
      }
      if (state.fileMenu && state.fileMenu.open) {
        if (!target.closest('#file-menu') && !target.closest('#prompt-input')) {
          closeFileMenu();
        }
      }
      if (state.settingMenu && !target.closest('.setting-select-wrap')) {
        state.settingMenu = false;
        renderSettings();
      }
    });

    document.addEventListener('keydown', (event) => {
      if (state.settingMenu && event.key === 'Escape') {
        event.preventDefault();
        state.settingMenu = false;
        renderSettings();
        return;
      }
      if (state.openMenu) {
        if (event.key === 'Escape') {
          event.preventDefault();
          closeMenus();
          return;
        }
        if (event.key === 'ArrowDown') {
          event.preventDefault();
          moveMenu(1);
          return;
        }
        if (event.key === 'ArrowUp') {
          event.preventDefault();
          moveMenu(-1);
          return;
        }
        if (event.key === 'Enter') {
          event.preventDefault();
          activateMenuItem();
          return;
        }
      }
      if (event.key === 'Escape' && !$('diff-modal').classList.contains('hidden')) {
        event.preventDefault();
        closeDiff();
      } else if (event.key === 'Escape' && state.fileMenu && state.fileMenu.open) {
        event.preventDefault();
        closeFileMenu();
      } else if (event.key === 'Escape' && currentRun()) {
        event.preventDefault();
        cancelRun();
      } else if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'n') {
        event.preventDefault();
        newSession(null);
      } else if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'k') {
        event.preventDefault();
        setView('agents');
        focusPrompt();
      }
    });

    const chat = $('chat');
    chat.addEventListener('scroll', onChatScroll);
    $('jump-latest').addEventListener('click', async () => {
      state.autoScroll = true;
      if (hasNewer() && state.currentSessionId) {
        await reloadTail();
      } else {
        renderWindow();
        scrollToBottom();
      }
    });

    let resizeQueued = false;
    window.addEventListener('resize', () => {
      if (resizeQueued) return;
      resizeQueued = true;
      requestAnimationFrame(() => {
        resizeQueued = false;
        if (state.view === 'agents') renderWindow();
      });
    });

    if (tauri && tauri.window && typeof tauri.window.getCurrentWindow === 'function') {
      const appWindow = tauri.window.getCurrentWindow();
      $('win-min').addEventListener('click', () => appWindow.minimize().catch(() => {}));
      $('win-max').addEventListener('click', () => appWindow.toggleMaximize().catch(() => {}));
      $('win-close').addEventListener('click', () => appWindow.close().catch(() => {}));
    }
  }

  async function init() {
    bindEvents();
    if (!invoke || !listen) {
      setStatus('error');
      $('status-text').textContent = 'Tauri runtime unavailable';
      return;
    }
    try {
      const boot = await invoke('get_bootstrap');
      applyBootstrap(boot);
      await listen('stream_event', (event) => handleStreamEvent(event.payload));
      await listen('session_updated', (event) => handleSessionUpdated(event.payload));
      await listen('install_event', (event) => handleInstallEvent(event.payload));
      await listen('run_started', (event) => handleRunStarted(event.payload));
      setStatus(idleStatus());
      if (state.sessions.length > 0) {
        await openSession(state.sessions[0].id);
      } else {
        renderWindow();
        focusPrompt();
        refreshGit();
      }
    } catch (err) {
      setStatus('error');
      $('status-text').textContent = errorText(err);
    }
  }

  init();
})();
