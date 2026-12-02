import { test, expect } from "@playwright/test";
import { spawn, execFileSync } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { resolve } from "node:path";
import { createServer } from "node:net";

// The todo board draws today's todos for a project as lanes (one per top-level
// todo) of state columns. Each test runs its own server on an empty data
// directory and fills the Claude project the way Claude's tracking does.
let directory, server, base, env;
const binary = resolve("../target/debug/totui");
const cli = (...args) =>
  JSON.parse(
    execFileSync(binary, ["--local", "todo", ...args, "--project", "Claude"], {
      env,
      encoding: "utf8",
      // The CLI names its destination on stderr; keep it out of the test log.
      stdio: ["ignore", "pipe", "ignore"],
    }),
  );
const create = (spec) => cli("create", "--json", JSON.stringify(spec));
const stateOf = (id) => cli("get", id).state;

test.beforeEach(async () => {
  directory = mkdtempSync(resolve(tmpdir(), "totui-todo-board-"));
  env = { ...process.env, TOTUI_DATA_DIR: directory };
  const socket = createServer();
  await new Promise((done) => socket.listen(0, "127.0.0.1", done));
  const port = socket.address().port;
  await new Promise((done) => socket.close(done));
  base = `http://127.0.0.1:${port}`;
  server = spawn(binary, ["--local", "web", "--port", String(port)], {
    env,
    stdio: "ignore",
  });
  await expect
    .poll(async () => {
      try {
        return (await fetch(`${base}/api/health`)).status;
      } catch {
        return 0;
      }
    })
    .toBe(200);
  const made = await fetch(`${base}/api/projects`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ name: "Claude" }),
  });
  expect(made.status).toBe(201);
});
test.afterEach(async () => {
  if (server?.exitCode === null) {
    server.kill();
    await new Promise((done) => server.once("exit", done));
  }
  rmSync(directory, { recursive: true, force: true });
});

const lane = (page, title) =>
  page.locator(".lane").filter({
    has: page.locator(".lane-title", { hasText: title }),
  });
const cardIn = (scope, text) =>
  scope.locator(".todo-card").filter({ hasText: text });
// Cells are found by the state a todo has, through the column holding it.
const COLUMN_OF = {
  " ": "backlog",
  ">": "ready",
  "*": "progress",
  "!": "attention",
  "?": "attention",
  x: "done",
  "-": "done",
};
const cellIn = (scope, state) =>
  scope.locator(`.lane-cell[data-column="${COLUMN_OF[state]}"]`);

function fill() {
  const wipe = create({ content: "Claude: wipe-night", state: "*" });
  const step = create({
    content: "Wire the night cycle",
    state: "*",
    parent_id: wipe.id,
  });
  const nested = create({
    content: "Tune the fog",
    parent_id: step.id,
  });
  const later = create({ content: "Write the tests", parent_id: wipe.id });
  const old = create({ content: "Claude: polaris", state: "x" });
  create({ content: "Ship it", state: "x", parent_id: old.id });
  const loose = create({ content: "A todo on its own" });
  return { wipe, step, nested, later, old, loose };
}

test("lanes follow top-level todos, cards sit in their state's column, finished lanes hide", async ({
  page,
}) => {
  fill();
  await page.goto(`${base}/todo-board`);
  await expect(page.locator("#project")).toHaveValue("Claude");
  await expect(page.locator("#connection")).toHaveText("Live");

  const wipe = lane(page, "Claude: wipe-night");
  await expect(wipe.locator(".lane-progress")).toHaveText("0/3 done");
  await expect(cardIn(cellIn(wipe, "*"), "Wire the night cycle")).toBeVisible();
  await expect(cardIn(cellIn(wipe, " "), "Write the tests")).toBeVisible();
  // A grandchild names the todo it sits under.
  await expect(cardIn(cellIn(wipe, " "), "Tune the fog")).toContainText(
    "Wire the night cycle",
  );
  await expect(
    cardIn(lane(page, "Ungrouped"), "A todo on its own"),
  ).toBeVisible();

  // The finished polaris lane is hidden until asked for.
  await expect(lane(page, "Claude: polaris")).toHaveCount(0);
  await expect(page.locator("#show-finished-label")).toHaveText(
    "Show finished (1)",
  );
  await page.locator("#show-finished").check();
  await expect(
    cardIn(cellIn(lane(page, "Claude: polaris"), "x"), "Ship it"),
  ).toBeVisible();

  // The group picker narrows the board to one lane and keeps it in the URL.
  await page.locator("#group").selectOption("Claude: wipe-night");
  await expect(page.locator(".lane")).toHaveCount(1);
  await expect(page).toHaveURL(/group=Claude%3A\+wipe-night/);
});

test("dragging a card to another column sets its state, only within its lane", async ({
  page,
}) => {
  const todos = fill();
  await page.goto(`${base}/todo-board`);
  const wipe = lane(page, "Claude: wipe-night");
  await cardIn(wipe, "Write the tests").dragTo(cellIn(wipe, "x"));
  await expect(cardIn(cellIn(wipe, "x"), "Write the tests")).toBeVisible();
  await expect.poll(() => stateOf(todos.later.id)).toBe("x");
  await expect(wipe.locator(".lane-progress")).toHaveText("1/3 done");

  // Another lane's column is not a drop target, so nothing changes.
  await cardIn(wipe, "Tune the fog").dragTo(
    cellIn(lane(page, "Ungrouped"), "x"),
  );
  await expect(cardIn(cellIn(wipe, " "), "Tune the fog")).toBeVisible();
  expect(stateOf(todos.nested.id)).toBe(" ");
});

test("a focused card takes its state from the number keys", async ({
  page,
}) => {
  const todos = fill();
  await page.goto(`${base}/todo-board`);
  const wipe = lane(page, "Claude: wipe-night");
  await cardIn(wipe, "Write the tests").focus();
  // Keys follow the columns: 1 Backlog, 2 Ready, 3 In progress, 4 Attention
  // needed, 5 Done. Attention needed sets important.
  await page.keyboard.press("4");
  await expect(cardIn(cellIn(wipe, "!"), "Write the tests")).toBeVisible();
  await expect.poll(() => stateOf(todos.later.id)).toBe("!");
  await page.keyboard.press("2");
  await expect(cardIn(cellIn(wipe, ">"), "Write the tests")).toBeVisible();
  await expect.poll(() => stateOf(todos.later.id)).toBe(">");
  await expect(cardIn(wipe, "Write the tests")).toBeFocused();
});

test("writes from the CLI show up without a reload", async ({ page }) => {
  const todos = fill();
  await page.goto(`${base}/todo-board`);
  await expect(page.locator("#connection")).toHaveText("Live");
  const wipe = lane(page, "Claude: wipe-night");
  await expect(cardIn(cellIn(wipe, "*"), "Wire the night cycle")).toBeVisible();
  cli("update", todos.step.id, "--state", "x");
  create({ content: "Fresh step", parent_id: todos.wipe.id });
  await expect(cardIn(cellIn(wipe, "x"), "Wire the night cycle")).toBeVisible();
  await expect(cardIn(cellIn(wipe, " "), "Fresh step")).toBeVisible();
});

test("a lane's done column shows its latest three cards until expanded", async ({
  page,
}) => {
  const root = create({ content: "Claude: long-job", state: "*" });
  for (let i = 1; i <= 5; i++)
    create({ content: `Finished step ${i}`, state: "x", parent_id: root.id });
  create({ content: "Last open step", parent_id: root.id });
  await page.goto(`${base}/todo-board`);
  const done = cellIn(lane(page, "Claude: long-job"), "x");
  await expect(done.locator(".todo-card")).toHaveCount(3);
  await expect(cardIn(done, "Finished step 5")).toBeVisible();
  await expect(cardIn(done, "Finished step 1")).toHaveCount(0);
  await done.getByRole("button", { name: "+2 more" }).click();
  await expect(done.locator(".todo-card")).toHaveCount(5);
  await done.getByRole("button", { name: "Show fewer" }).click();
  await expect(done.locator(".todo-card")).toHaveCount(3);
});

test("the board reads Backlog, Ready, In progress, Attention needed, Done", async ({
  page,
}) => {
  const root = create({ content: "Claude: ready-check", state: "*" });
  create({ content: "Free to pick up", state: ">", parent_id: root.id });
  create({ content: "Not refined yet", parent_id: root.id });
  await page.goto(`${base}/todo-board`);
  await expect(page.locator(".lane-columns h2")).toHaveText([
    /^Backlog/,
    /^Ready/,
    /^In progress/,
    /^Attention needed/,
    /^Done/,
  ]);
  const lane1 = lane(page, "Claude: ready-check");
  await expect(cardIn(cellIn(lane1, ">"), "Free to pick up")).toBeVisible();
  await expect(cardIn(cellIn(lane1, " "), "Not refined yet")).toBeVisible();
  await cardIn(lane1, "Not refined yet").dragTo(cellIn(lane1, ">"));
  await expect(cardIn(cellIn(lane1, ">"), "Not refined yet")).toBeVisible();
});

test("questions and important todos share Attention needed; cancelled sit in Done", async ({
  page,
}) => {
  const root = create({ content: "Claude: attention-check", state: "*" });
  const question = create({
    content: "Which port?",
    state: "?",
    parent_id: root.id,
  });
  create({ content: "Check the key", state: "!", parent_id: root.id });
  create({ content: "Dropped idea", state: "-", parent_id: root.id });
  const open = create({ content: "Plain step", parent_id: root.id });
  await page.goto(`${base}/todo-board`);
  const lane1 = lane(page, "Claude: attention-check");
  const attention = cellIn(lane1, "?");
  await expect(cardIn(attention, "Which port?")).toContainText("question");
  await expect(cardIn(attention, "Check the key")).toContainText("important");
  await expect(cardIn(cellIn(lane1, "x"), "Dropped idea")).toContainText(
    "cancelled",
  );

  // Dropping a card on Attention needed marks it important; a question
  // already there stays a question.
  await cardIn(lane1, "Plain step").dragTo(attention);
  await expect.poll(() => stateOf(open.id)).toBe("!");
  await cardIn(lane1, "Which port?").focus();
  await page.keyboard.press("4");
  expect(stateOf(question.id)).toBe("?");
});
