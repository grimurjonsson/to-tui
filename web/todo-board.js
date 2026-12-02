"use strict";
// The todo board: today's todos for one project, a few state columns and one
// lane per top-level todo. A card moves between columns of its own lane, which
// sets that todo's state through the same API the Tasks page uses.
const $ = (id) => document.getElementById(id);
// Backlog is the plain pending state ([ ]): not yet refined. Ready ([>]) is
// work anyone, a person or an agent, may pick up without asking. A column can
// hold several states: questions and important todos both wait on a person, so
// they share "Attention needed", and cancelled todos sit with the done ones
// rather than taking a column of their own. Dropping a card on a column sets
// the column's first state.
const COLUMNS = [
  { key: "backlog", states: [" "], label: "Backlog" },
  { key: "ready", states: [">"], label: "Ready" },
  { key: "progress", states: ["*"], label: "In progress" },
  { key: "attention", states: ["!", "?"], label: "Attention needed" },
  { key: "done", states: ["x", "-"], label: "Done" },
];
const STATE_LABELS = {
  " ": "Backlog",
  ">": "Ready",
  "*": "In progress",
  "?": "Question",
  "!": "Important",
  x: "Done",
  "-": "Cancelled",
};
const columnOf = (state) =>
  COLUMNS.find((column) => column.states.includes(state)) || COLUMNS[0];
const UNGROUPED = "__ungrouped__";
// The done column shows this many of its latest cards before folding.
const FOLD_AFTER = 3;
const expanded = new Set();
const isFinished = (state) => state === "x" || state === "-";
const query = new URLSearchParams(location.search);
let project = query.get("project") || "";
let group = query.get("group") || "";
let projects = [];
let snapshot = null;
let rendered = null;
let dragged = null;
let saving = false,
  refreshing = false,
  pending = false;
let showFinished = false;
try {
  showFinished = localStorage.getItem("todo-board:show-finished") === "1";
} catch {}

function element(tag, text, className) {
  const node = document.createElement(tag);
  if (text !== undefined && text !== "") node.textContent = text;
  if (className) node.className = className;
  return node;
}
function message(text) {
  $("error").textContent = text;
  $("error").hidden = !text;
}
async function api(path, options = {}) {
  const response = await fetch(path, {
    cache: "no-store",
    ...options,
    headers: { "Content-Type": "application/json" },
  });
  if (response.status === 401) {
    document.body.replaceChildren(
      element("p", "Your session ended. Reload to sign in again."),
    );
    events.close();
    throw new Error("Session ended");
  }
  const data = await response.json().catch(() => ({}));
  if (!response.ok)
    throw new Error(data.error || `Request failed (${response.status})`);
  return data;
}

/**
 * The lanes a list of todos makes, in list order. Each top-level todo with
 * children is a lane holding every todo below it; top-level todos without
 * children share one "Ungrouped" lane. A todo made in the TUI has an indent but
 * may have no parent_id, so the parent is the nearest todo above with a
 * smaller indent, as totui itself works it out.
 */
function lanesOf(items) {
  const parentOf = new Map();
  const trail = [];
  for (const item of items) {
    const indent = item.indent_level || 0;
    while (trail.length && trail[trail.length - 1].indent >= indent)
      trail.pop();
    parentOf.set(
      item.id,
      item.parent_id || trail[trail.length - 1]?.id || null,
    );
    trail.push({ id: item.id, indent });
  }
  const byId = new Map(items.map((item) => [item.id, item]));
  const lanes = [];
  const loose = [];
  let current = null;
  for (const item of items) {
    if ((item.indent_level || 0) === 0) {
      current = { id: item.id, root: item, cards: [] };
      lanes.push(current);
      continue;
    }
    if (!current) {
      loose.push({ item, path: [] });
      continue;
    }
    // The todos between the lane's root and this one, for the card's breadcrumb.
    const path = [];
    const seen = new Set();
    let at = parentOf.get(item.id);
    while (at && at !== current.id && !seen.has(at)) {
      seen.add(at);
      const parent = byId.get(at);
      if (!parent) break;
      path.unshift(parent.content);
      at = parentOf.get(at);
    }
    current.cards.push({ item, path });
  }
  const grouped = lanes.filter((lane) => lane.cards.length > 0);
  for (const lane of lanes)
    if (lane.cards.length === 0) loose.push({ item: lane.root, path: [] });
  if (loose.length) grouped.push({ id: UNGROUPED, root: null, cards: loose });
  for (const lane of grouped) {
    const all = lane.cards.map((card) => card.item);
    lane.done = all.filter((item) => isFinished(item.state)).length;
    lane.total = all.length;
    lane.finished =
      lane.done === lane.total && (!lane.root || isFinished(lane.root.state));
    lane.title = lane.root ? lane.root.content : "Ungrouped";
  }
  return grouped;
}

function clearDrag() {
  dragged = null;
  document
    .querySelectorAll(".dragging,.drop-target")
    .forEach((node) => node.classList.remove("dragging", "drop-target"));
}

// Moves a todo to a column. A todo already in that column keeps its state, so a
// question dropped on "Attention needed" stays a question.
async function moveTo(item, column) {
  if (column.states.includes(item.state)) return;
  return setState(item, column.states[0]);
}

async function setState(item, state) {
  if (saving || item.state === state) return;
  saving = true;
  const previous = item.state;
  item.state = state;
  rendered = null;
  render();
  try {
    await api(
      `/api/todos/${encodeURIComponent(item.id)}?project=${encodeURIComponent(project)}`,
      {
        method: "PATCH",
        body: JSON.stringify({
          state,
          expected_revision: snapshot?.revision,
        }),
      },
    );
    message("");
  } catch (error) {
    item.state = previous;
    message(error.message);
  } finally {
    saving = false;
    refresh();
  }
}

function card(entry, lane) {
  const { item, path } = entry;
  const node = element("article", "", "todo-card");
  node.dataset.id = item.id;
  node.dataset.state = item.state;
  node.tabIndex = 0;
  node.draggable = true;
  node.setAttribute(
    "aria-label",
    `${item.content}, ${STATE_LABELS[item.state] || "Backlog"}`,
  );
  node.append(element("strong", item.content));
  const meta = element("div", "", "card-meta");
  // In a column that holds several states, name the one this card is in.
  if (columnOf(item.state).states.length > 1 && item.state !== "x")
    meta.append(
      element("span", STATE_LABELS[item.state].toLowerCase(), "card-state"),
    );
  if (item.priority) meta.append(element("span", item.priority, "priority"));
  if (item.due_date) meta.append(element("span", `due ${item.due_date}`));
  if (path.length) {
    const crumb = element("span", path.join(" › "), "crumb");
    crumb.title = crumb.textContent;
    meta.append(crumb);
  }
  if (meta.childElementCount) node.append(meta);
  node.ondragstart = (event) => {
    if (saving) {
      event.preventDefault();
      return;
    }
    dragged = { item, lane: lane.id };
    event.dataTransfer.effectAllowed = "move";
    event.dataTransfer.setData("text/plain", item.id);
    node.classList.add("dragging");
  };
  node.ondragend = () => {
    clearDrag();
    refresh();
  };
  node.onkeydown = (event) => {
    const index = Number(event.key) - 1;
    if (
      event.altKey ||
      event.ctrlKey ||
      event.metaKey ||
      !Number.isInteger(index) ||
      !COLUMNS[index]
    )
      return;
    event.preventDefault();
    const id = item.id;
    moveTo(item, COLUMNS[index]).then(() =>
      document
        .querySelector(`.todo-card[data-id="${CSS.escape(id)}"]`)
        ?.focus(),
    );
  };
  return node;
}

function cell(lane, column) {
  const node = element("div", "", "lane-cell");
  node.dataset.lane = lane.id;
  node.dataset.column = column.key;
  node.ondragover = (event) => {
    if (!dragged || saving || dragged.lane !== lane.id) return;
    if (column.states.includes(dragged.item.state)) return;
    event.preventDefault();
    event.dataTransfer.dropEffect = "move";
    node.classList.add("drop-target");
  };
  node.ondragleave = (event) => {
    if (!node.contains(event.relatedTarget))
      node.classList.remove("drop-target");
  };
  node.ondrop = (event) => {
    event.preventDefault();
    const item = dragged?.lane === lane.id ? dragged.item : null;
    clearDrag();
    if (item) moveTo(item, column);
  };
  const entries = lane.cards.filter((entry) =>
    column.states.includes(entry.item.state),
  );
  // A lane's finished work piles up; show only the latest few unless asked.
  const key = `${lane.id}:${column.key}`;
  const folds = column.states.every(isFinished) && entries.length > FOLD_AFTER;
  const isOpen = expanded.has(key);
  const shown = folds && !isOpen ? entries.slice(-FOLD_AFTER) : entries;
  for (const entry of shown) node.append(card(entry, lane));
  if (folds) {
    const more = element(
      "button",
      isOpen ? "Show fewer" : `+${entries.length - FOLD_AFTER} more`,
      "textlink lane-more",
    );
    more.type = "button";
    more.onclick = () => {
      if (isOpen) expanded.delete(key);
      else expanded.add(key);
      rendered = null;
      render();
    };
    node.append(more);
  }
  return node;
}

function render() {
  const items = snapshot?.items || [];
  const lanes = lanesOf(items);
  if (group && !lanes.some((lane) => lane.title === group)) group = "";
  const finishedCount = lanes.filter((lane) => lane.finished).length;
  $("show-finished").checked = showFinished;
  $("show-finished-label").textContent = `Show finished (${finishedCount})`;
  $("group").replaceChildren(
    new Option("All groups", ""),
    ...lanes.map((lane) => new Option(lane.title, lane.title)),
  );
  $("group").value = group;
  const shown = lanes.filter((lane) =>
    group ? lane.title === group : showFinished || !lane.finished,
  );
  const open = items.filter((item) => !isFinished(item.state)).length;
  $("summary").textContent =
    `${items.length} ${items.length === 1 ? "todo" : "todos"}, ${open} open, in ${lanes.length} ${lanes.length === 1 ? "group" : "groups"}`;
  const tasksHref = `/?project=${encodeURIComponent(project)}`;
  $("tasks-link").href = tasksHref;
  $("tasks-page-link").href = tasksHref;
  $("kanban-page-link").href = `/kanban?project=${encodeURIComponent(project)}`;

  const signature = JSON.stringify([
    project,
    group,
    showFinished,
    [...expanded],
    items,
  ]);
  if (signature === rendered) return;
  rendered = signature;
  const focused = document.activeElement?.dataset?.id;
  const board = $("board");
  if (!shown.length) {
    board.replaceChildren(
      element(
        "p",
        items.length
          ? "Every group is finished. Tick Show finished to see them."
          : `No todos in ${project || "this project"} today.`,
        "board-empty",
      ),
    );
    return;
  }
  board.style.setProperty("--columns", COLUMNS.length);
  const header = element("div", "", "lane-columns");
  COLUMNS.forEach(({ states, label }, index) => {
    const heading = element("h2", label);
    const count = shown.reduce(
      (sum, lane) =>
        sum +
        lane.cards.filter((entry) => states.includes(entry.item.state)).length,
      0,
    );
    heading.append(element("span", String(count)));
    heading.title = `Press ${index + 1} on a focused card to set ${label}`;
    header.append(heading);
  });
  const rows = shown.map((lane) => {
    const section = element("section", "", "lane");
    section.dataset.lane = lane.id;
    if (lane.finished) section.classList.add("finished");
    const heading = element("h3", "", "lane-heading");
    if (lane.root) {
      const mark = element("span", `[${lane.root.state}]`, "state-mark");
      mark.dataset.state = lane.root.state;
      heading.append(mark);
    }
    heading.append(
      element("span", lane.title, "lane-title"),
      element("span", `${lane.done}/${lane.total} done`, "lane-progress"),
    );
    const cells = element("div", "", "lane-cells");
    for (const column of COLUMNS) cells.append(cell(lane, column));
    section.append(heading, cells);
    return section;
  });
  board.replaceChildren(header, ...rows);
  if (focused)
    document
      .querySelector(`.todo-card[data-id="${CSS.escape(focused)}"]`)
      ?.focus();
}

function remember() {
  const params = new URLSearchParams();
  if (project) params.set("project", project);
  if (group) params.set("group", group);
  history.replaceState(null, "", `?${params}`);
}

async function refresh() {
  if (saving || refreshing || dragged) {
    pending = true;
    return;
  }
  refreshing = true;
  try {
    projects = (await api("/api/projects")).projects || [];
    if (!projects.some((p) => p.name === project))
      project = projects.some((p) => p.name === "Claude")
        ? "Claude"
        : projects[0]?.name || "default";
    $("project").replaceChildren(
      ...projects.map((p) => new Option(p.name, p.name)),
    );
    $("project").value = project;
    snapshot = await api(`/api/todos?project=${encodeURIComponent(project)}`);
    render();
    remember();
    if (!saving) message("");
  } catch (error) {
    message(error.message);
  } finally {
    refreshing = false;
    if (pending) {
      pending = false;
      refresh();
    }
  }
}

$("project").onchange = () => {
  project = $("project").value;
  group = "";
  snapshot = null;
  refresh();
};
$("group").onchange = () => {
  group = $("group").value;
  render();
  remember();
};
$("show-finished").onchange = () => {
  showFinished = $("show-finished").checked;
  try {
    localStorage.setItem("todo-board:show-finished", showFinished ? "1" : "0");
  } catch {}
  render();
};
$("refresh").onclick = () => refresh();

// The server sends "change" whenever the todo store changes, including writes
// from the CLI and the TUI, so Claude's progress shows up as it happens.
const events = new EventSource("/api/events");
events.onopen = () => {
  $("connection").textContent = "Live";
  $("connection").className = "connected";
  refresh();
};
events.addEventListener("change", refresh);
events.onerror = () => {
  $("connection").textContent = "Reconnecting";
  $("connection").className = "";
};
window.addEventListener("focus", refresh);
setInterval(() => {
  if (!document.hidden) refresh();
}, 15000);
refresh();
