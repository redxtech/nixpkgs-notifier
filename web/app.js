const AUTO_REFRESH_INTERVAL_MS = 15_000;
const EVENTS_LIMIT = 50;
const DEFAULT_REPO = "NixOS/nixpkgs";
const API_KEY_STORAGE_KEY = "nixpkgs_notifier_api_key";
const HEX_SHA_RE = /^[0-9a-f]{7,40}$/i;
const REPO_SEGMENT_RE = /^[A-Za-z0-9._-]+$/;

const MILESTONE_META = {
  item_added: {
    label: "Added",
    detail: "Added to watch list (item_added)",
    badgeClass: "ms-item_added",
  },
  pr_merged: {
    label: "Merged",
    detail: "Pull request merged (pr_merged)",
    badgeClass: "ms-pr_merged",
  },
  pr_nixpkgs_unstable: {
    label: "nixpkgs-unstable",
    detail: "Landed in nixpkgs-unstable (pr_nixpkgs_unstable)",
    badgeClass: "ms-pr_nixpkgs_unstable",
  },
  pr_nixos_unstable: {
    label: "nixos-unstable",
    detail: "Landed in nixos-unstable (pr_nixos_unstable)",
    badgeClass: "ms-pr_nixos_unstable",
  },
  pr_closed: {
    label: "Closed (unmerged)",
    detail: "Pull request closed without merge (pr_closed)",
    badgeClass: "ms-pr_closed",
  },
  issue_closed: {
    label: "Issue closed",
    detail: "Issue closed (issue_closed)",
    badgeClass: "ms-issue_closed",
  },
};

function describeMilestone(rawCode) {
  const code = typeof rawCode === "string" ? rawCode.trim() : "";
  if (code.startsWith("branch:")) {
    const branch = code.slice(7);
    const label = branch || code;
    let badgeClass = "ms-branch";
    if (branch === "nixpkgs-unstable") {
      badgeClass = "ms-branch ms-nixpkgs-unstable";
    } else if (branch === "nixos-unstable") {
      badgeClass = "ms-branch ms-nixos-unstable";
    }
    return {
      label,
      detail: `Landed in ${branch} (${code})`,
      badgeClass,
    };
  }
  if (Object.prototype.hasOwnProperty.call(MILESTONE_META, code)) {
    return MILESTONE_META[code];
  }
  return {
    label: code || "unknown",
    detail: code || "Milestone event",
    badgeClass: "ms-unknown",
  };
}

const DELIVERY_META = {
  delivered: {
    label: "Delivered",
    detail: "Webhook delivered (delivered)",
  },
  pending: {
    label: "Pending",
    detail: "Queued for webhook delivery (pending)",
  },
  skipped_baseline: {
    label: "Baseline",
    detail: "Recorded at watch time. No notification sent (skipped_baseline).",
  },
  skipped_disabled: {
    label: "Muted",
    detail: "Notification disabled by event filter (skipped_disabled)",
  },
};

const state = {
  config: null,
  items: [],
  events: [],
  hasLoadedOnce: false,
  loadError: null,
  statusFilter: "active",
  searchQuery: "",
  isPolling: false,
  isSubmitting: false,
  removingKeys: new Set(),
  refreshSeq: 0,
  refreshInFlight: false,
};

let memoryApiKey = "";
let storageFallbackActive = false;
let pendingAuthAction = null;
let pointerStartedInsideDialogCard = false;

const dom = {
  defaultRepoChip: document.getElementById("default-repo-chip"),
  configSummaryChip: document.getElementById("config-summary-chip"),
  ingestDefaultRepo: document.getElementById("ingest-default-repo"),
  healthBadge: document.getElementById("health-badge"),
  healthText: document.getElementById("health-text"),
  lastSynced: document.getElementById("last-synced"),
  apiKeyBtn: document.getElementById("api-key-btn"),
  apiKeyBtnLabel: document.getElementById("api-key-btn-label"),
  pollBtn: document.getElementById("poll-btn"),
  pollBtnLabel: document.getElementById("poll-btn-label"),
  statusBanner: document.getElementById("status-banner"),
  statusBannerText: document.getElementById("status-banner-text"),
  statusBannerClose: document.getElementById("status-banner-close"),
  ingestForm: document.getElementById("ingest-form"),
  ingestInput: document.getElementById("ingest-input"),
  ingestSubmit: document.getElementById("ingest-submit"),
  ingestFeedback: document.getElementById("ingest-feedback"),
  ingestFeedbackText: document.getElementById("ingest-feedback-text"),
  ingestFeedbackClose: document.getElementById("ingest-feedback-close"),
  tabs: Array.from(document.querySelectorAll(".tab-btn[data-status]")),
  countActive: document.getElementById("count-active"),
  countCompleted: document.getElementById("count-completed"),
  countAll: document.getElementById("count-all"),
  searchInput: document.getElementById("search-input"),
  searchClear: document.getElementById("search-clear"),
  itemsContainer: document.getElementById("items-container"),
  eventsCount: document.getElementById("events-count"),
  eventsContainer: document.getElementById("events-container"),
  apiKeyDialog: document.getElementById("api-key-dialog"),
  apiKeyDialogClose: document.getElementById("api-key-dialog-close"),
  apiKeyDialogMessage: document.getElementById("api-key-dialog-message"),
  apiKeyForm: document.getElementById("api-key-form"),
  apiKeyInput: document.getElementById("api-key-input"),
  apiKeyError: document.getElementById("api-key-error"),
  apiKeyClear: document.getElementById("api-key-clear"),
  apiKeyCancel: document.getElementById("api-key-cancel"),
  apiKeySave: document.getElementById("api-key-save"),
};

/**
 * Create a DOM element safely using standard DOM APIs.
 */
function el(tag, attrs = null, children = null) {
  const node = document.createElement(tag);

  if (attrs) {
    for (const [key, value] of Object.entries(attrs)) {
      if (value === null || value === undefined || value === false) {
        continue;
      }
      if (key === "className") {
        node.className = String(value);
      } else if (key === "textContent") {
        node.textContent = String(value);
      } else if (key === "dataset" && typeof value === "object") {
        for (const [dKey, dVal] of Object.entries(value)) {
          if (dVal !== null && dVal !== undefined) {
            node.dataset[dKey] = String(dVal);
          }
        }
      } else if (key.startsWith("on") && typeof value === "function") {
        node.addEventListener(key.slice(2).toLowerCase(), value);
      } else if (value === true) {
        node.setAttribute(key, "");
      } else {
        node.setAttribute(key, String(value));
      }
    }
  }

  appendChildren(node, children);
  return node;
}

function appendChildren(parent, children) {
  if (children === null || children === undefined || children === false) {
    return;
  }
  if (Array.isArray(children)) {
    for (const child of children) {
      appendChildren(parent, child);
    }
    return;
  }
  if (children instanceof Node) {
    parent.appendChild(children);
    return;
  }
  parent.appendChild(document.createTextNode(String(children)));
}

/**
 * Validate external URLs before assigning to an anchor href.
 * Rejects any scheme other than http:// or https://.
 */
function safeExternalUrl(rawUrl) {
  if (typeof rawUrl !== "string") {
    return null;
  }
  const trimmed = rawUrl.trim();
  if (!trimmed.startsWith("https://") && !trimmed.startsWith("http://")) {
    return null;
  }
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol === "https:" || parsed.protocol === "http:") {
      return parsed.href;
    }
  } catch {
    return null;
  }
  return null;
}

function createExternalLinkOrSpan(rawUrl, text, linkClass, spanClass = linkClass) {
  const validHref = safeExternalUrl(rawUrl);
  if (validHref) {
    return el("a", {
      href: validHref,
      target: "_blank",
      rel: "noopener noreferrer",
      className: linkClass,
      textContent: text,
    });
  }
  return el("span", {
    className: spanClass,
    textContent: text,
  });
}

function pluralize(count, singular, plural = `${singular}s`) {
  return count === 1 ? singular : plural;
}

function formatKindLabel(kind) {
  return kind === "issue" ? "Issue" : "PR";
}

function getActiveDefaultRepo() {
  const configured = state.config?.default_repo;
  if (typeof configured === "string" && configured.trim()) {
    return configured.trim();
  }
  return DEFAULT_REPO;
}

function splitRepoSlug(rawRepo) {
  if (typeof rawRepo !== "string") {
    return null;
  }
  const trimmed = rawRepo.trim();
  if (!trimmed) {
    return null;
  }
  const parts = trimmed.split("/");
  if (parts.length !== 2) {
    return null;
  }
  const [owner, name] = parts;
  if (
    !owner ||
    !name ||
    owner === "." ||
    owner === ".." ||
    name === "." ||
    name === ".." ||
    !REPO_SEGMENT_RE.test(owner) ||
    !REPO_SEGMENT_RE.test(name)
  ) {
    return null;
  }
  return { owner, name };
}

function isNixpkgsRepo(rawRepo) {
  return (
    typeof rawRepo === "string" &&
    rawRepo.trim().toLowerCase() === "nixos/nixpkgs"
  );
}

function formatItemRef(rawRepo, number) {
  const repo = typeof rawRepo === "string" ? rawRepo.trim() : "";
  return repo ? `${repo}#${number}` : `#${number}`;
}

function itemIdentityKey(rawRepo, number) {
  const repo = typeof rawRepo === "string" ? rawRepo.trim().toLowerCase() : "";
  return `${repo}#${number}`;
}

function createItemRefBadge(rawUrl, rawRepo, number) {
  const repo = typeof rawRepo === "string" ? rawRepo.trim() : "";
  const numberPart = `#${number}`;
  const children = repo
    ? [
        el("span", { className: "ref-repo", textContent: repo }),
        el("span", { className: "ref-number", textContent: numberPart }),
      ]
    : [el("span", { className: "ref-number", textContent: numberPart })];

  const validHref = safeExternalUrl(rawUrl);
  if (validHref) {
    return el(
      "a",
      {
        href: validHref,
        target: "_blank",
        rel: "noopener noreferrer",
        className: "number-badge",
      },
      children
    );
  }
  return el("span", { className: "number-badge" }, children);
}

const shortDateFormatter = new Intl.DateTimeFormat(undefined, {
  month: "short",
  day: "2-digit",
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
  hour12: false,
});

const shortDateWithYearFormatter = new Intl.DateTimeFormat(undefined, {
  year: "numeric",
  month: "short",
  day: "2-digit",
  hour: "2-digit",
  minute: "2-digit",
  hour12: false,
});

const syncClockFormatter = new Intl.DateTimeFormat(undefined, {
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
  hour12: false,
});

function formatDisplayTimestamp(isoString) {
  if (!isoString) {
    return "—";
  }
  const date = new Date(isoString);
  if (Number.isNaN(date.getTime())) {
    return String(isoString);
  }
  const now = new Date();
  if (date.getFullYear() !== now.getFullYear()) {
    return shortDateWithYearFormatter.format(date);
  }
  return shortDateFormatter.format(date);
}

function formatUtcTimestamp(isoString) {
  if (!isoString) {
    return "unknown time";
  }
  const date = new Date(isoString);
  if (Number.isNaN(date.getTime())) {
    return String(isoString);
  }
  return date.toISOString().replace("T", " ").replace(/\.\d{3}Z$/, " UTC");
}

function showBanner(container, textNode, variant, message) {
  container.className = container.classList.contains("ingest-feedback")
    ? `banner ingest-feedback banner-${variant}`
    : `banner status-banner banner-${variant}`;
  textNode.textContent = message;
  container.hidden = false;
}

function hideBanner(container) {
  container.hidden = true;
}

function getStoredApiKey() {
  if (storageFallbackActive) {
    return memoryApiKey;
  }
  try {
    const value = window.localStorage.getItem(API_KEY_STORAGE_KEY);
    return typeof value === "string" ? value.trim() : "";
  } catch {
    storageFallbackActive = true;
    return memoryApiKey;
  }
}

function setStoredApiKey(rawKey) {
  const trimmed = typeof rawKey === "string" ? rawKey.trim() : "";
  memoryApiKey = trimmed;
  try {
    if (trimmed) {
      window.localStorage.setItem(API_KEY_STORAGE_KEY, trimmed);
    } else {
      window.localStorage.removeItem(API_KEY_STORAGE_KEY);
    }
    storageFallbackActive = false;
  } catch {
    storageFallbackActive = true;
  }
}

function clearStoredApiKey() {
  memoryApiKey = "";
  try {
    window.localStorage.removeItem(API_KEY_STORAGE_KEY);
    storageFallbackActive = false;
  } catch {
    storageFallbackActive = true;
  }
}

function hasStoredApiKey() {
  return getStoredApiKey().length > 0;
}

function requiresApiKeyBeforeRequest() {
  return state.config?.auth_required === true && !hasStoredApiKey();
}

function renderApiKeyControl() {
  if (!dom.apiKeyBtn) {
    return;
  }
  const keyPresent = hasStoredApiKey();
  const authRequired = state.config?.auth_required === true;
  const shouldShow = authRequired || keyPresent;

  dom.apiKeyBtn.hidden = !shouldShow;
  dom.apiKeyBtn.classList.toggle("is-set", keyPresent);
  if (dom.apiKeyBtnLabel) {
    dom.apiKeyBtnLabel.textContent = keyPresent ? "API Key Set" : "API Key";
  }
  dom.apiKeyBtn.title = keyPresent
    ? "Update or clear the stored API key"
    : "Set the server API key";
}

function isApiKeyDialogOpen() {
  if (!dom.apiKeyDialog) {
    return false;
  }
  return (
    Boolean(dom.apiKeyDialog.open) || dom.apiKeyDialog.hasAttribute("open")
  );
}

function showApiKeyInlineError(message) {
  if (!dom.apiKeyError) {
    return;
  }
  dom.apiKeyError.textContent = message;
  dom.apiKeyError.hidden = false;
}

function hideApiKeyInlineError() {
  if (!dom.apiKeyError) {
    return;
  }
  dom.apiKeyError.textContent = "";
  dom.apiKeyError.hidden = true;
}

function openApiKeyDialog({ mode = "manual" } = {}) {
  if (!dom.apiKeyDialog) {
    return;
  }

  const keyPresent = hasStoredApiKey();
  hideApiKeyInlineError();

  if (dom.apiKeyDialogMessage) {
    if (mode === "rejected") {
      dom.apiKeyDialogMessage.textContent =
        "The server rejected the API key. Enter a valid key to continue.";
      dom.apiKeyDialogMessage.className = "api-key-dialog-message is-error";
    } else if (mode === "required") {
      dom.apiKeyDialogMessage.textContent =
        "This server requires an API key for changes. Enter the server API key to continue.";
      dom.apiKeyDialogMessage.className = "api-key-dialog-message is-notice";
    } else if (keyPresent) {
      dom.apiKeyDialogMessage.textContent =
        "Update the stored server API key, or clear it from this browser.";
      dom.apiKeyDialogMessage.className = "api-key-dialog-message";
    } else {
      dom.apiKeyDialogMessage.textContent =
        "Enter the server API key to add, remove, or poll watched items.";
      dom.apiKeyDialogMessage.className = "api-key-dialog-message";
    }
  }

  if (dom.apiKeyClear) {
    dom.apiKeyClear.hidden = !keyPresent;
  }

  if (dom.apiKeyInput) {
    dom.apiKeyInput.value = "";
    dom.apiKeyInput.placeholder = keyPresent
      ? "Enter new API key"
      : "Enter API key";
  }

  if (!isApiKeyDialogOpen()) {
    if (typeof dom.apiKeyDialog.showModal === "function") {
      try {
        dom.apiKeyDialog.classList.remove("is-fallback-modal");
        dom.apiKeyDialog.showModal();
      } catch {
        dom.apiKeyDialog.classList.add("is-fallback-modal");
        dom.apiKeyDialog.setAttribute("open", "");
      }
    } else {
      dom.apiKeyDialog.classList.add("is-fallback-modal");
      dom.apiKeyDialog.setAttribute("open", "");
    }
  }

  if (dom.apiKeyInput) {
    dom.apiKeyInput.focus();
  }
}

function closeApiKeyDialog() {
  if (!dom.apiKeyDialog) {
    return;
  }
  hideApiKeyInlineError();
  if (dom.apiKeyInput) {
    dom.apiKeyInput.value = "";
  }
  if (
    typeof dom.apiKeyDialog.close === "function" &&
    dom.apiKeyDialog.open &&
    !dom.apiKeyDialog.classList.contains("is-fallback-modal")
  ) {
    dom.apiKeyDialog.close();
  } else {
    dom.apiKeyDialog.removeAttribute("open");
    dom.apiKeyDialog.classList.remove("is-fallback-modal");
  }
}

function dismissApiKeyDialog() {
  pendingAuthAction = null;
  closeApiKeyDialog();
}

function promptForApiKey({ mode, onAuthenticated }) {
  pendingAuthAction =
    typeof onAuthenticated === "function" ? onAuthenticated : null;
  openApiKeyDialog({ mode });
}

function handleApiKeyFormSubmit(event) {
  event.preventDefault();
  const candidate = dom.apiKeyInput ? dom.apiKeyInput.value.trim() : "";
  if (!candidate) {
    showApiKeyInlineError(
      hasStoredApiKey()
        ? "Enter a new API key, or select Clear Key to remove the stored key."
        : "Enter an API key before you save."
    );
    if (dom.apiKeyInput) {
      dom.apiKeyInput.focus();
    }
    return;
  }

  setStoredApiKey(candidate);
  renderApiKeyControl();

  const actionToResume = pendingAuthAction;
  pendingAuthAction = null;
  closeApiKeyDialog();

  if (typeof actionToResume === "function") {
    void actionToResume();
  } else {
    showBanner(
      dom.statusBanner,
      dom.statusBannerText,
      "info",
      "Saved the API key in this browser."
    );
  }
}

function handleApiKeyClear() {
  clearStoredApiKey();
  renderApiKeyControl();
  pendingAuthAction = null;
  closeApiKeyDialog();
  showBanner(
    dom.statusBanner,
    dom.statusBannerText,
    "info",
    "Cleared the stored API key from this browser."
  );
}

async function parseErrorMessage(response) {
  const fallback = `Request failed (HTTP ${response.status}).`;
  try {
    const text = await response.text();
    if (!text) {
      return fallback;
    }
    try {
      const parsed = JSON.parse(text);
      if (parsed && typeof parsed.error === "string" && parsed.error.trim()) {
        return parsed.error.trim();
      }
    } catch {
      return text.trim().slice(0, 280) || fallback;
    }
  } catch {
    return fallback;
  }
  return fallback;
}

async function requestJson(url, options = {}) {
  const method = String(options.method || "GET").toUpperCase();
  const headers = new Headers(options.headers || {});
  headers.set("Accept", "application/json");
  if (options.body !== undefined && !headers.has("Content-Type")) {
    headers.set("Content-Type", "application/json");
  }
  if (
    (method === "POST" || method === "DELETE") &&
    !headers.has("Authorization")
  ) {
    const apiKey = getStoredApiKey();
    if (apiKey) {
      headers.set("Authorization", `Bearer ${apiKey}`);
    }
  }

  const response = await fetch(url, {
    ...options,
    headers,
  });

  if (!response.ok) {
    const errorMessage = await parseErrorMessage(response);
    const error = new Error(errorMessage);
    error.status = response.status;
    throw error;
  }

  if (response.status === 204) {
    return { status: response.status, data: null };
  }

  const data = await response.json();
  return { status: response.status, data };
}

function setHealthIndicator(isHealthy) {
  if (isHealthy) {
    dom.healthBadge.className = "health-badge is-online";
    dom.healthText.textContent = "Daemon online";
  } else {
    dom.healthBadge.className = "health-badge is-offline";
    dom.healthText.textContent = "Daemon unreachable";
  }
}

function updateLastSyncedTimestamp(date) {
  dom.lastSynced.textContent = `Last synced ${syncClockFormatter.format(date)}`;
  dom.lastSynced.title = formatUtcTimestamp(date.toISOString());
}

async function refreshHealth() {
  try {
    const { data } = await requestJson("/api/v1/health");
    const ok = Boolean(data && data.status === "ok");
    setHealthIndicator(ok);
    return ok;
  } catch {
    setHealthIndicator(false);
    return false;
  }
}

function renderConfigSection() {
  renderApiKeyControl();

  const defaultRepo = getActiveDefaultRepo();
  if (dom.defaultRepoChip) {
    dom.defaultRepoChip.textContent = defaultRepo;
    dom.defaultRepoChip.title = `Default repository for bare item numbers: ${defaultRepo}`;
  }
  if (dom.ingestDefaultRepo) {
    dom.ingestDefaultRepo.textContent = defaultRepo;
  }
  if (dom.ingestInput) {
    dom.ingestInput.placeholder = `351234 (in ${defaultRepo}), owner/repo#42, or GitHub URL`;
  }

  if (!dom.configSummaryChip) {
    return;
  }
  if (!state.config || typeof state.config !== "object") {
    dom.configSummaryChip.hidden = true;
    return;
  }

  const defaultBranches = Array.isArray(state.config.default_rule?.branches)
    ? state.config.default_rule.branches
    : [];
  const reposMap =
    state.config.repos &&
    typeof state.config.repos === "object" &&
    !Array.isArray(state.config.repos)
      ? state.config.repos
      : {};
  const extraRepoEntries = Object.entries(reposMap).filter(
    ([slug]) => slug.trim().toLowerCase() !== defaultRepo.toLowerCase()
  );

  const repoCount = 1 + extraRepoEntries.length;
  const extraBranchCount = extraRepoEntries.reduce((sum, [, rule]) => {
    const list = Array.isArray(rule?.branches) ? rule.branches : [];
    return sum + list.length;
  }, 0);
  const totalBranchCount = defaultBranches.length + extraBranchCount;

  const repoSummary = `${repoCount} ${pluralize(repoCount, "repo")}`;
  const branchSummary = `${totalBranchCount} ${pluralize(
    totalBranchCount,
    "branch",
    "branches"
  )}`;
  dom.configSummaryChip.textContent = `${repoSummary} · ${branchSummary}`;

  const ruleTooltips = [
    `${defaultRepo} (default): ${
      defaultBranches.length > 0 ? defaultBranches.join(" → ") : "merge/close only"
    }`,
    ...extraRepoEntries.map(([slug, rule]) => {
      const branches = Array.isArray(rule?.branches) ? rule.branches : [];
      return `${slug}: ${
        branches.length > 0 ? branches.join(" → ") : "merge/close only"
      }`;
    }),
  ];
  dom.configSummaryChip.title = `Configured repository rules — ${ruleTooltips.join(" • ")}`;
  dom.configSummaryChip.hidden = false;
}

async function refreshDashboard({ silent = false } = {}) {
  if (state.refreshInFlight && silent) {
    return;
  }
  const seq = ++state.refreshSeq;
  state.refreshInFlight = true;

  try {
    const [healthResult, configResult, itemsResult, eventsResult] =
      await Promise.allSettled([
        requestJson("/api/v1/health"),
        requestJson("/api/v1/config"),
        requestJson("/api/v1/items?status=all"),
        requestJson(`/api/v1/events?limit=${EVENTS_LIMIT}`),
      ]);

    if (seq !== state.refreshSeq) {
      return;
    }

    const healthOk =
      healthResult.status === "fulfilled" &&
      Boolean(healthResult.value.data && healthResult.value.data.status === "ok");

    if (
      configResult.status === "fulfilled" &&
      configResult.value.data &&
      typeof configResult.value.data === "object"
    ) {
      state.config = configResult.value.data;
    }

    let dataLoaded = false;
    let firstError = null;

    if (itemsResult.status === "fulfilled" && Array.isArray(itemsResult.value.data)) {
      state.items = itemsResult.value.data;
      dataLoaded = true;
    } else if (itemsResult.status === "rejected") {
      firstError = itemsResult.reason;
    }

    if (eventsResult.status === "fulfilled" && Array.isArray(eventsResult.value.data)) {
      state.events = eventsResult.value.data;
      dataLoaded = true;
    } else if (!firstError && eventsResult.status === "rejected") {
      firstError = eventsResult.reason;
    }

    setHealthIndicator(healthOk || (dataLoaded && !firstError));

    if (firstError) {
      state.loadError = firstError.message || "Could not contact the daemon.";
      if (!silent) {
        showBanner(
          dom.statusBanner,
          dom.statusBannerText,
          "error",
          `Could not refresh data: ${state.loadError}`
        );
      }
    } else {
      state.loadError = null;
      state.hasLoadedOnce = true;
      updateLastSyncedTimestamp(new Date());
    }

    renderConfigSection();
    renderItemsSection();
    renderEventsSection();
  } finally {
    if (seq === state.refreshSeq) {
      state.refreshInFlight = false;
    }
  }
}

function itemMatchesSearch(item, rawQuery) {
  const query = rawQuery.trim().toLowerCase();
  if (!query) {
    return true;
  }
  const repoText = String(item.repo ?? "").toLowerCase();
  const numberText = String(item.number ?? "");
  const hashNumberText = `#${numberText}`;
  const repoRefText = repoText ? `${repoText}#${numberText}` : hashNumberText;
  const titleText = String(item.title ?? "").toLowerCase();
  const baseText = String(item.base_ref ?? "").toLowerCase();
  const shaText = String(item.merge_commit_sha ?? "").toLowerCase();
  const targetBranchesMatch = Array.isArray(item.target_branches)
    ? item.target_branches.some((branch) =>
        String(branch).toLowerCase().includes(query)
      )
    : false;

  return (
    repoText.includes(query) ||
    repoRefText.includes(query) ||
    hashNumberText.includes(query) ||
    numberText.includes(query) ||
    titleText.includes(query) ||
    baseText.includes(query) ||
    shaText.includes(query) ||
    targetBranchesMatch
  );
}

function describeMilestoneOutcome(ev) {
  if (ev.is_baseline || ev.delivery_status === "skipped_baseline") {
    return "Baseline (recorded when added, no notification sent)";
  }
  if (ev.delivery_status === "skipped_disabled") {
    return "Muted (notification disabled by event filter)";
  }
  if (ev.delivery_status === "delivered") {
    return ev.delivered_at
      ? `Notified at ${formatUtcTimestamp(ev.delivered_at)}`
      : "Notified";
  }
  if (ev.delivery_status === "pending") {
    return ev.last_error
      ? `Notification pending (last error: ${ev.last_error})`
      : "Notification pending";
  }
  return String(ev.delivery_status || "Recorded");
}

function buildReachedStageTitle(label, ev) {
  return `${label} — Reached ${formatUtcTimestamp(ev.reached_at)} • ${describeMilestoneOutcome(ev)}`;
}

function stageSubtagForEvent(ev) {
  if (!ev) {
    return null;
  }
  if (ev.is_baseline || ev.delivery_status === "skipped_baseline") {
    return { text: "baseline", className: "stage-subtag" };
  }
  if (ev.delivery_status === "skipped_disabled") {
    return { text: "muted", className: "stage-subtag stage-subtag-muted" };
  }
  return null;
}

function buildPipelineStage({
  label,
  statusClass,
  toneClass = "",
  indicator,
  title,
  subtag = null,
}) {
  const classes = ["pipeline-stage", statusClass, toneClass]
    .filter(Boolean)
    .join(" ");

  return el("div", { className: classes, title }, [
    el("span", {
      className: "stage-indicator",
      "aria-hidden": "true",
      textContent: indicator,
    }),
    el("span", { textContent: label }),
    subtag
      ? el("span", { className: subtag.className, textContent: subtag.text })
      : null,
  ]);
}

function buildArrow() {
  return el("span", {
    className: "pipeline-arrow",
    "aria-hidden": "true",
    textContent: "→",
  });
}

function branchStageTone(branchName, branchIndex) {
  if (branchName === "nixpkgs-unstable") {
    return "tone-nixpkgs";
  }
  if (branchName === "nixos-unstable") {
    return "tone-nixos";
  }
  return branchIndex % 2 === 0 ? "tone-branch" : "tone-nixos";
}

function renderMilestonePipeline(item) {
  const milestones = Array.isArray(item.milestones) ? item.milestones : [];
  const byMilestone = new Map();
  for (const ev of milestones) {
    if (ev && typeof ev.milestone === "string") {
      const code = ev.milestone.trim();
      byMilestone.set(code, ev);
      if (
        code === "pr_nixpkgs_unstable" &&
        !byMilestone.has("branch:nixpkgs-unstable")
      ) {
        byMilestone.set("branch:nixpkgs-unstable", ev);
      } else if (
        code === "pr_nixos_unstable" &&
        !byMilestone.has("branch:nixos-unstable")
      ) {
        byMilestone.set("branch:nixos-unstable", ev);
      }
    }
  }

  const nodes = [];

  if (item.kind === "issue") {
    const closedEvent = byMilestone.get("issue_closed");
    const isClosed = Boolean(closedEvent) || item.state === "closed";

    nodes.push(
      buildPipelineStage({
        label: "Open",
        statusClass: isClosed ? "is-past" : "is-current",
        indicator: isClosed ? "✓" : "●",
        title: isClosed ? "Issue opened before closure" : "Issue is open",
      }),
      buildArrow(),
      closedEvent
        ? buildPipelineStage({
            label: "Closed",
            statusClass: "is-reached",
            toneClass: "tone-issue",
            indicator: "✓",
            title: buildReachedStageTitle("Closed", closedEvent),
            subtag: stageSubtagForEvent(closedEvent),
          })
        : buildPipelineStage({
            label: "Closed",
            statusClass: isClosed ? "is-reached" : "is-pending",
            toneClass: isClosed ? "tone-issue" : "",
            indicator: isClosed ? "✓" : "○",
            title: isClosed ? "Closed" : "Closed — Waiting for issue closure",
          })
    );
  } else if (byMilestone.has("pr_closed")) {
    const closedPrEvent = byMilestone.get("pr_closed");
    nodes.push(
      buildPipelineStage({
        label: "Closed (unmerged)",
        statusClass: "is-reached",
        toneClass: "tone-unmerged",
        indicator: "✕",
        title: buildReachedStageTitle("Closed (unmerged)", closedPrEvent),
        subtag: stageSubtagForEvent(closedPrEvent),
      })
    );
  } else if (
    Array.isArray(item.target_branches) &&
    item.target_branches.length > 0
  ) {
    const stages = [
      { key: "pr_merged", label: "Merged", tone: "tone-teal" },
      ...item.target_branches.map((rawBranch, branchIndex) => {
        const branchName = String(rawBranch);
        return {
          key: `branch:${branchName}`,
          label: branchName,
          tone: branchStageTone(branchName, branchIndex),
        };
      }),
    ];

    stages.forEach((stage, index) => {
      if (index > 0) {
        nodes.push(buildArrow());
      }
      const ev = byMilestone.get(stage.key);
      if (ev) {
        nodes.push(
          buildPipelineStage({
            label: stage.label,
            statusClass: "is-reached",
            toneClass: stage.tone,
            indicator: "✓",
            title: buildReachedStageTitle(stage.label, ev),
            subtag: stageSubtagForEvent(ev),
          })
        );
      } else {
        nodes.push(
          buildPipelineStage({
            label: stage.label,
            statusClass: "is-pending",
            indicator: "○",
            title: `${stage.label} — Not reached yet`,
          })
        );
      }
    });
  } else {
    const stageLabel = item.base_ref ? `Merged (${item.base_ref})` : "Merged";
    const mergedEvent = byMilestone.get("pr_merged");
    if (mergedEvent) {
      nodes.push(
        buildPipelineStage({
          label: stageLabel,
          statusClass: "is-reached",
          toneClass: "tone-teal",
          indicator: "✓",
          title: buildReachedStageTitle(stageLabel, mergedEvent),
          subtag: stageSubtagForEvent(mergedEvent),
        })
      );
    } else {
      nodes.push(
        buildPipelineStage({
          label: stageLabel,
          statusClass: "is-pending",
          indicator: "○",
          title: `${stageLabel} — Waiting for merge`,
        })
      );
    }
  }

  return el(
    "div",
    {
      className: "pipeline",
      "aria-label": "Milestone progress",
    },
    nodes
  );
}

function renderItemCard(item) {
  const number = item.number;
  const repo = typeof item.repo === "string" ? item.repo.trim() : "";
  const itemRef = formatItemRef(repo, number);
  const identityKey = itemIdentityKey(repo, number);
  const isRemoving = state.removingKeys.has(identityKey);
  const kindClass = item.kind === "issue" ? "kind-issue" : "kind-pr";
  const kindLabel = formatKindLabel(item.kind);

  const numberNode = createItemRefBadge(item.html_url, repo, number);
  const titleNode = createExternalLinkOrSpan(
    item.html_url,
    item.title || `${kindLabel} ${itemRef}`,
    "item-title-link",
    "item-title-text"
  );

  const removeButton = el("button", {
    type: "button",
    className: "btn btn-remove",
    disabled: isRemoving,
    "aria-label": `Remove ${itemRef}`,
    textContent: isRemoving ? "Removing..." : "Remove",
    onClick: () => handleRemoveItem(item),
  });

  const isOpen = item.state === "open";
  const stateLabel = item.state === "closed" ? "closed" : "open";
  const metaNodes = [
    el(
      "span",
      {
        className: `meta-pill state-pill ${isOpen ? "state-open" : "state-closed"}`,
        title: `GitHub state: ${stateLabel}`,
      },
      [
        el("span", { className: "state-dot", "aria-hidden": "true" }),
        el("span", { textContent: stateLabel }),
      ]
    ),
  ];

  if (item.base_ref) {
    metaNodes.push(
      el("span", {
        className: "meta-pill branch-pill",
        title: `Target base branch: ${item.base_ref}`,
        textContent: `base:${item.base_ref}`,
      })
    );
  }

  if (item.merge_commit_sha) {
    const fullSha = String(item.merge_commit_sha);
    const shortSha = fullSha.slice(0, 7);
    const repoParts = splitRepoSlug(repo || getActiveDefaultRepo());
    if (HEX_SHA_RE.test(fullSha) && repoParts) {
      metaNodes.push(
        el("a", {
          className: "meta-pill sha-pill",
          href: `https://github.com/${encodeURIComponent(
            repoParts.owner
          )}/${encodeURIComponent(repoParts.name)}/commit/${encodeURIComponent(
            fullSha
          )}`,
          target: "_blank",
          rel: "noopener noreferrer",
          title: `Merge commit ${fullSha}`,
          textContent: shortSha,
        })
      );
    } else {
      metaNodes.push(
        el("span", {
          className: "meta-pill sha-pill",
          title: `Merge commit ${fullSha}`,
          textContent: shortSha,
        })
      );
    }
  }

  if (item.kind === "pr" && isNixpkgsRepo(repo)) {
    const trackerHref = `https://nixpk.gs/pr-tracker.html?pr=${encodeURIComponent(String(number))}`;
    metaNodes.push(
      el(
        "a",
        {
          className: "tracker-link",
          href: trackerHref,
          target: "_blank",
          rel: "noopener noreferrer",
          title: `Open ${itemRef} on nixpk.gs PR tracker`,
        },
        [
          el("span", { textContent: "nixpk.gs tracker" }),
          el("span", { "aria-hidden": "true", textContent: "↗" }),
        ]
      )
    );
  }

  return el("article", { className: "item-card" }, [
    el("div", { className: "item-top" }, [
      el("div", { className: "item-heading" }, [
        numberNode,
        el("span", { className: `kind-pill ${kindClass}`, textContent: kindLabel }),
        titleNode,
      ]),
      removeButton,
    ]),
    el("div", { className: "item-meta" }, metaNodes),
    renderMilestonePipeline(item),
  ]);
}

function renderEmptyItemsState({ activeCount, completedCount, totalCount }) {
  if (!state.hasLoadedOnce && state.loadError) {
    return el("div", { className: "empty-state" }, [
      el("p", {
        className: "empty-title",
        textContent: "Could not load watched items",
      }),
      el("p", {
        className: "empty-body",
        textContent: state.loadError,
      }),
    ]);
  }

  if (state.searchQuery.trim()) {
    return el("div", { className: "empty-state" }, [
      el("p", {
        className: "empty-title",
        textContent: "No matching items",
      }),
      el("p", {
        className: "empty-body",
        textContent:
          "No watched items in this tab match your filter. Clear the filter or select another tab.",
      }),
    ]);
  }

  if (totalCount === 0) {
    return el("div", { className: "empty-state" }, [
      el("p", {
        className: "empty-title",
        textContent: "No watched items yet",
      }),
      el("p", {
        className: "empty-body",
        textContent:
          "Submit a pull request or issue above to track its milestones.",
      }),
    ]);
  }

  if (state.statusFilter === "active" && activeCount === 0 && completedCount > 0) {
    return el("div", { className: "empty-state" }, [
      el("p", {
        className: "empty-title",
        textContent: "No active items",
      }),
      el("p", {
        className: "empty-body",
        textContent:
          "All watched items reached their final milestone. Select Completed to view finished items.",
      }),
    ]);
  }

  return el("div", { className: "empty-state" }, [
    el("p", {
      className: "empty-title",
      textContent: "No completed items",
    }),
    el("p", {
      className: "empty-body",
      textContent:
        "Active items move here after they close, merge without tracked branches, or reach every target branch.",
    }),
  ]);
}

function renderItemsSection() {
  let activeCount = 0;
  let completedCount = 0;

  for (const item of state.items) {
    if (item.tracking_status === "completed") {
      completedCount += 1;
    } else {
      activeCount += 1;
    }
  }
  const totalCount = state.items.length;

  dom.countActive.textContent = String(activeCount);
  dom.countCompleted.textContent = String(completedCount);
  dom.countAll.textContent = String(totalCount);

  for (const tab of dom.tabs) {
    const isSelected = tab.dataset.status === state.statusFilter;
    tab.classList.toggle("is-active", isSelected);
    tab.setAttribute("aria-selected", isSelected ? "true" : "false");
  }

  const visibleItems = state.items.filter((item) => {
    if (state.statusFilter === "active" && item.tracking_status !== "active") {
      return false;
    }
    if (
      state.statusFilter === "completed" &&
      item.tracking_status !== "completed"
    ) {
      return false;
    }
    return itemMatchesSearch(item, state.searchQuery);
  });

  if (visibleItems.length === 0) {
    dom.itemsContainer.replaceChildren(
      renderEmptyItemsState({ activeCount, completedCount, totalCount })
    );
    return;
  }

  const cards = visibleItems.map((item) => renderItemCard(item));
  dom.itemsContainer.replaceChildren(...cards);
}

function renderEventRow(entry) {
  const repo = typeof entry.repo === "string" ? entry.repo.trim() : "";
  const itemRef = formatItemRef(repo, entry.item_number);
  const kindLabel = formatKindLabel(entry.item_kind);
  const kindClass = entry.item_kind === "issue" ? "kind-issue" : "kind-pr";

  const milestoneCode = String(entry.milestone || "");
  const milestoneInfo = describeMilestone(milestoneCode);

  const deliveryCode = String(entry.delivery_status || "");
  const hasKnownDelivery = Object.prototype.hasOwnProperty.call(
    DELIVERY_META,
    deliveryCode
  );
  const deliveryInfo = hasKnownDelivery
    ? DELIVERY_META[deliveryCode]
    : {
        label: deliveryCode || "unknown",
        detail: deliveryCode || "Delivery status",
      };
  const deliveryBadgeClass = hasKnownDelivery
    ? `dl-${deliveryCode}`
    : "dl-unknown";

  let deliveryTitle = deliveryInfo.detail;
  if (deliveryCode === "delivered" && entry.delivered_at) {
    deliveryTitle = `${deliveryInfo.detail} • Sent ${formatUtcTimestamp(entry.delivered_at)}`;
  }

  const deliveryBadges = [
    el("span", {
      className: `delivery-badge ${deliveryBadgeClass}`,
      title: deliveryTitle,
      dataset: { deliveryStatus: deliveryCode },
      textContent: deliveryInfo.label,
    }),
  ];

  const hasError =
    typeof entry.last_error === "string" && entry.last_error.trim().length > 0;
  if (hasError) {
    deliveryBadges.push(
      el("span", {
        className: "error-badge",
        title: entry.last_error,
        textContent: "! Delivery error",
      })
    );
  }

  return el("tr", null, [
    el("td", { className: "event-time" }, [
      el("time", {
        datetime: entry.reached_at || "",
        title: formatUtcTimestamp(entry.reached_at),
        textContent: formatDisplayTimestamp(entry.reached_at),
      }),
    ]),
    el("td", null, [
      el("div", { className: "event-item-cell" }, [
        el("div", { className: "event-item-top" }, [
          createItemRefBadge(entry.html_url, repo, entry.item_number),
          el("span", {
            className: `kind-pill ${kindClass}`,
            textContent: kindLabel,
          }),
        ]),
        el("span", {
          className: "event-item-title",
          textContent: entry.item_title || `${kindLabel} ${itemRef}`,
        }),
      ]),
    ]),
    el("td", null, [
      el("span", {
        className: `milestone-badge ${milestoneInfo.badgeClass}`,
        title: milestoneInfo.detail,
        dataset: { milestone: milestoneCode },
        textContent: milestoneInfo.label,
      }),
    ]),
    el("td", null, [
      el("div", { className: "delivery-cell-wrap" }, [
        el("div", { className: "delivery-badges-row" }, deliveryBadges),
        hasError
          ? el("div", {
              className: "event-error-detail",
              textContent: entry.last_error,
            })
          : null,
      ]),
    ]),
  ]);
}

function renderEventsSection() {
  const sortedEvents = [...state.events].sort((a, b) => {
    const timeA = Date.parse(a.reached_at || "") || 0;
    const timeB = Date.parse(b.reached_at || "") || 0;
    if (timeB !== timeA) {
      return timeB - timeA;
    }
    return (b.id || 0) - (a.id || 0);
  });

  const count = sortedEvents.length;
  dom.eventsCount.textContent = `${count} ${pluralize(count, "event")}`;

  if (count === 0) {
    const emptyTitle =
      !state.hasLoadedOnce && state.loadError
        ? "Could not load milestone events"
        : "No milestone events yet";
    const emptyBody =
      !state.hasLoadedOnce && state.loadError
        ? state.loadError
        : "Milestone transitions and webhook delivery records appear here as watched items progress.";

    dom.eventsContainer.replaceChildren(
      el("div", { className: "empty-state" }, [
        el("p", { className: "empty-title", textContent: emptyTitle }),
        el("p", { className: "empty-body", textContent: emptyBody }),
      ])
    );
    return;
  }

  const thead = el("thead", null, [
    el("tr", null, [
      el("th", { scope: "col", textContent: "Timestamp" }),
      el("th", { scope: "col", textContent: "Item" }),
      el("th", { scope: "col", textContent: "Milestone" }),
      el("th", { scope: "col", textContent: "Delivery" }),
    ]),
  ]);

  const tbody = el(
    "tbody",
    null,
    sortedEvents.map((entry) => renderEventRow(entry))
  );

  const table = el("table", { className: "events-table" }, [thead, tbody]);
  dom.eventsContainer.replaceChildren(table);
}

async function submitWatchItem(rawValue) {
  if (state.isSubmitting) {
    return;
  }

  if (requiresApiKeyBeforeRequest()) {
    hideBanner(dom.ingestFeedback);
    promptForApiKey({
      mode: "required",
      onAuthenticated: () => submitWatchItem(rawValue),
    });
    return;
  }

  state.isSubmitting = true;
  dom.ingestSubmit.disabled = true;
  dom.ingestSubmit.textContent = "Adding...";

  try {
    const { status, data } = await requestJson("/api/v1/items", {
      method: "POST",
      body: JSON.stringify({ input: rawValue }),
    });

    const kindLabel = formatKindLabel(data.kind);
    const itemRef = formatItemRef(
      data.repo || getActiveDefaultRepo(),
      data.number
    );
    const completedNote =
      data.tracking_status === "completed" ? " (completed)" : "";

    if (status === 201) {
      showBanner(
        dom.ingestFeedback,
        dom.ingestFeedbackText,
        "success",
        `Added ${kindLabel} ${itemRef}: ${data.title}${completedNote}`
      );
    } else {
      showBanner(
        dom.ingestFeedback,
        dom.ingestFeedbackText,
        "info",
        `Already watched: ${kindLabel} ${itemRef} (${data.title})${completedNote}.`
      );
    }

    if (dom.ingestInput.value.trim() === rawValue) {
      dom.ingestInput.value = "";
    }
    await refreshDashboard({ silent: true });
  } catch (err) {
    if (err && err.status === 401) {
      hideBanner(dom.ingestFeedback);
      promptForApiKey({
        mode: "rejected",
        onAuthenticated: () => submitWatchItem(rawValue),
      });
      return;
    }
    showBanner(
      dom.ingestFeedback,
      dom.ingestFeedbackText,
      "error",
      err.message || "Could not add item."
    );
  } finally {
    state.isSubmitting = false;
    dom.ingestSubmit.disabled = false;
    dom.ingestSubmit.textContent = "Watch";
  }
}

async function handleIngestSubmit(event) {
  event.preventDefault();
  if (state.isSubmitting) {
    return;
  }

  const rawValue = dom.ingestInput.value.trim();
  if (!rawValue) {
    showBanner(
      dom.ingestFeedback,
      dom.ingestFeedbackText,
      "error",
      "Enter a number, owner/repo#number, or a GitHub pull request or issue URL."
    );
    dom.ingestInput.focus();
    return;
  }

  await submitWatchItem(rawValue);
}

async function handleRemoveItem(item) {
  const number = item.number;
  const repo = typeof item.repo === "string" ? item.repo.trim() : "";
  const identityKey = itemIdentityKey(repo, number);
  if (state.removingKeys.has(identityKey)) {
    return;
  }

  if (requiresApiKeyBeforeRequest()) {
    promptForApiKey({
      mode: "required",
      onAuthenticated: () => handleRemoveItem(item),
    });
    return;
  }

  state.removingKeys.add(identityKey);
  renderItemsSection();

  const itemRef = formatItemRef(repo, number);
  const repoParts = repo ? splitRepoSlug(repo) : null;
  const deleteUrl = repoParts
    ? `/api/v1/items/${encodeURIComponent(repoParts.owner)}/${encodeURIComponent(
        repoParts.name
      )}/${encodeURIComponent(String(number))}`
    : `/api/v1/items/${encodeURIComponent(String(number))}`;

  try {
    await requestJson(deleteUrl, {
      method: "DELETE",
    });

    state.items = state.items.filter(
      (candidate) =>
        itemIdentityKey(candidate.repo, candidate.number) !== identityKey
    );
    state.removingKeys.delete(identityKey);
    renderItemsSection();

    showBanner(
      dom.statusBanner,
      dom.statusBannerText,
      "info",
      `Removed ${itemRef} from watched items.`
    );

    await refreshDashboard({ silent: true });
  } catch (err) {
    state.removingKeys.delete(identityKey);
    renderItemsSection();
    if (err && err.status === 401) {
      promptForApiKey({
        mode: "rejected",
        onAuthenticated: () => handleRemoveItem(item),
      });
      return;
    }
    showBanner(
      dom.statusBanner,
      dom.statusBannerText,
      "error",
      `Could not remove ${itemRef}: ${err.message || "Request failed."}`
    );
  }
}

async function handleManualPoll() {
  if (state.isPolling) {
    return;
  }

  if (requiresApiKeyBeforeRequest()) {
    promptForApiKey({
      mode: "required",
      onAuthenticated: () => handleManualPoll(),
    });
    return;
  }

  state.isPolling = true;
  dom.pollBtn.disabled = true;
  dom.pollBtn.classList.add("is-polling");
  dom.pollBtn.setAttribute("aria-busy", "true");
  dom.pollBtnLabel.textContent = "Polling...";

  try {
    const { data } = await requestJson("/api/v1/poll", {
      method: "POST",
    });

    const checked = Number(data?.items_checked ?? 0);
    const recorded = Number(data?.milestones_recorded ?? 0);
    const sent = Number(data?.notifications_sent ?? 0);
    const retried = Number(data?.notifications_retried ?? 0);

    let summary =
      `Poll complete. Checked ${checked} ${pluralize(checked, "item")}, ` +
      `recorded ${recorded} ${pluralize(recorded, "milestone")}, ` +
      `and sent ${sent} ${pluralize(sent, "notification")}.`;

    if (retried > 0) {
      summary += ` Retried ${retried} pending ${pluralize(retried, "notification")}.`;
    }

    showBanner(dom.statusBanner, dom.statusBannerText, "success", summary);
    await refreshDashboard({ silent: true });
  } catch (err) {
    if (err && err.status === 401) {
      promptForApiKey({
        mode: "rejected",
        onAuthenticated: () => handleManualPoll(),
      });
      return;
    }
    showBanner(
      dom.statusBanner,
      dom.statusBannerText,
      "error",
      `Poll failed: ${err.message || "Request failed."}`
    );
    await refreshHealth();
  } finally {
    state.isPolling = false;
    dom.pollBtn.disabled = false;
    dom.pollBtn.classList.remove("is-polling");
    dom.pollBtn.removeAttribute("aria-busy");
    dom.pollBtnLabel.textContent = "Poll Now";
  }
}

function setStatusFilter(nextStatus) {
  if (!["active", "completed", "all"].includes(nextStatus)) {
    return;
  }
  state.statusFilter = nextStatus;
  renderItemsSection();
}

function attachEventListeners() {
  dom.ingestForm.addEventListener("submit", handleIngestSubmit);
  dom.pollBtn.addEventListener("click", handleManualPoll);

  if (dom.apiKeyBtn) {
    dom.apiKeyBtn.addEventListener("click", () => {
      pendingAuthAction = null;
      openApiKeyDialog({ mode: "manual" });
    });
  }

  if (dom.apiKeyForm) {
    dom.apiKeyForm.addEventListener("submit", handleApiKeyFormSubmit);
  }

  if (dom.apiKeyInput) {
    dom.apiKeyInput.addEventListener("input", hideApiKeyInlineError);
  }

  if (dom.apiKeyClear) {
    dom.apiKeyClear.addEventListener("click", handleApiKeyClear);
  }

  if (dom.apiKeyCancel) {
    dom.apiKeyCancel.addEventListener("click", dismissApiKeyDialog);
  }

  if (dom.apiKeyDialogClose) {
    dom.apiKeyDialogClose.addEventListener("click", dismissApiKeyDialog);
  }

  if (dom.apiKeyDialog) {
    dom.apiKeyDialog.addEventListener("cancel", () => {
      pendingAuthAction = null;
    });

    dom.apiKeyDialog.addEventListener("close", () => {
      if (!isApiKeyDialogOpen()) {
        pendingAuthAction = null;
        hideApiKeyInlineError();
        if (dom.apiKeyInput) {
          dom.apiKeyInput.value = "";
        }
      }
    });

    dom.apiKeyDialog.addEventListener("pointerdown", (event) => {
      pointerStartedInsideDialogCard = event.target !== dom.apiKeyDialog;
    });

    dom.apiKeyDialog.addEventListener("click", (event) => {
      const startedInside = pointerStartedInsideDialogCard;
      pointerStartedInsideDialogCard = false;
      if (event.target === dom.apiKeyDialog && !startedInside) {
        dismissApiKeyDialog();
      }
    });
  }

  document.addEventListener("keydown", (event) => {
    if (
      event.key === "Escape" &&
      dom.apiKeyDialog &&
      dom.apiKeyDialog.classList.contains("is-fallback-modal") &&
      isApiKeyDialogOpen()
    ) {
      event.preventDefault();
      dismissApiKeyDialog();
    }
  });

  window.addEventListener("storage", (event) => {
    if (event.key === API_KEY_STORAGE_KEY || event.key === null) {
      renderApiKeyControl();
    }
  });

  dom.statusBannerClose.addEventListener("click", () => {
    hideBanner(dom.statusBanner);
  });

  dom.ingestFeedbackClose.addEventListener("click", () => {
    hideBanner(dom.ingestFeedback);
  });

  dom.tabs.forEach((tab, index) => {
    tab.addEventListener("click", () => {
      setStatusFilter(tab.dataset.status);
    });

    tab.addEventListener("keydown", (event) => {
      if (event.key !== "ArrowRight" && event.key !== "ArrowLeft") {
        return;
      }
      event.preventDefault();
      const offset = event.key === "ArrowRight" ? 1 : -1;
      const nextIndex = (index + offset + dom.tabs.length) % dom.tabs.length;
      const nextTab = dom.tabs[nextIndex];
      nextTab.focus();
      setStatusFilter(nextTab.dataset.status);
    });
  });

  dom.searchInput.addEventListener("input", () => {
    state.searchQuery = dom.searchInput.value;
    dom.searchClear.hidden = state.searchQuery.length === 0;
    renderItemsSection();
  });

  dom.searchClear.addEventListener("click", () => {
    state.searchQuery = "";
    dom.searchInput.value = "";
    dom.searchClear.hidden = true;
    renderItemsSection();
    dom.searchInput.focus();
  });

  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible") {
      refreshDashboard({ silent: true });
    }
  });

  window.setInterval(() => {
    if (document.visibilityState === "visible") {
      refreshDashboard({ silent: true });
    }
  }, AUTO_REFRESH_INTERVAL_MS);
}

function init() {
  renderApiKeyControl();
  attachEventListeners();
  refreshDashboard({ silent: false });
}

init();
