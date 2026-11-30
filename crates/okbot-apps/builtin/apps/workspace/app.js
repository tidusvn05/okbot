// The built-in Workspace app (ADR 0022): a group's work items as a board, a list and one item.
"use strict";
(() => {
  const t = okbot.words({
    en: {
      title: "Workspace", board: "Board", list: "List", search: "Search", allProjects: "All projects",
      general: "Outside threads", anyone: "Everyone", mine: "Mine", nobody: "Unassigned",
      todo: "To do", doing: "Doing", blocked: "Blocked", review: "Review", done: "Done", dropped: "Dropped",
      low: "low", normal: "normal", high: "high", urgent: "urgent",
      add: "Add", newTitle: "New item", assignee: "Assignee", where: "{name} · {n} open · today {today}",
      paused: "This workspace is {state}: read-only.", due: "due {d}", late: "overdue {d}",
      back: "← Back", save: "Save", del: "Delete", sureDelete: "Delete “{title}” and its subtasks?",
      fTitle: "Title", fDesc: "Description", fStatus: "Status", fProgress: "Progress (%)",
      fPriority: "Priority", fWho: "Assignees (comma-separated)", fDue: "Due", fLabels: "Labels (comma-separated)",
      fComment: "Comment for the history", subtasks: "Subtasks", addSub: "Add subtask", history: "History",
      spec: "Spec: {id}", saved: "Saved.", loading: "Loading…", empty: "Nothing here yet. Mention the bot in the group to add an item.",
      count: "{n} items", failed: "Could not do that: {why}", notFound: "No such item here.",
      project: "Project", subtaskOf: "subtask of {title}",
      decisions: "Decisions", noDecisions: "No decisions yet. Mention the bot (\"we agreed to…\") or let always mode find them.",
      fStarts: "Meeting starts (attendees are the assignees)", meeting: "🗓 {at}",
    },
    vi: {
      title: "Không gian làm việc", board: "Bảng", list: "Danh sách", search: "Tìm", allProjects: "Mọi project",
      general: "Ngoài thread", anyone: "Mọi người", mine: "Của tôi", nobody: "Chưa giao",
      todo: "Cần làm", doing: "Đang làm", blocked: "Bị chặn", review: "Chờ duyệt", done: "Xong", dropped: "Bỏ",
      low: "thấp", normal: "thường", high: "cao", urgent: "gấp",
      add: "Thêm", newTitle: "Việc mới", assignee: "Người làm", where: "{name} · {n} việc mở · hôm nay {today}",
      paused: "Workspace này đang {state}: chỉ xem.", due: "hạn {d}", late: "quá hạn {d}",
      back: "← Quay lại", save: "Lưu", del: "Xoá", sureDelete: "Xoá “{title}” và các việc con?",
      fTitle: "Tiêu đề", fDesc: "Mô tả", fStatus: "Trạng thái", fProgress: "Tiến độ (%)",
      fPriority: "Ưu tiên", fWho: "Người làm (cách nhau bằng dấu phẩy)", fDue: "Hạn", fLabels: "Nhãn (cách nhau bằng dấu phẩy)",
      fComment: "Ghi chú vào lịch sử", subtasks: "Việc con", addSub: "Thêm việc con", history: "Lịch sử",
      spec: "Spec: {id}", saved: "Đã lưu.", loading: "Đang tải…", empty: "Chưa có việc nào. Mention bot trong nhóm để thêm.",
      count: "{n} việc", failed: "Không làm được: {why}", notFound: "Không có việc này.",
      project: "Project", subtaskOf: "việc con của {title}",
      decisions: "Quyết định", noDecisions: "Chưa có quyết định nào. Mention bot (\"chốt là…\") hoặc để chế độ always tự ghi.",
      fStarts: "Giờ họp (người dự là người được giao)", meeting: "🗓 {at}",
    },
  });
  const { h } = okbot;
  const $ = (id) => document.getElementById(id);
  const COLUMNS = ["todo", "doing", "blocked", "review", "done"];
  const STATUSES = [...COLUMNS, "dropped"];
  const PRIORITIES = ["low", "normal", "high", "urgent"];

  let ws = null;
  let items = [];
  let can = { write: false };
  const state = {
    tab: { "/list": "list", "/decisions": "decisions" }[okbot.view.path] ?? "board",
    project: okbot.view.params.project ?? "",
    who: okbot.view.params.mine ? "mine" : "",
    q: "",
  };

  const say = (text) => { $("message").textContent = text ?? ""; };
  const option = (select, value, label) => select.append(h("option", { value }, label));
  const list = (text) => text.split(",").map((s) => s.trim()).filter(Boolean);
  const short = (d) => d.slice(8, 10) + "/" + d.slice(5, 7);

  async function act(fn, after) {
    try {
      const out = await fn();
      say(t("saved"));
      await load();
      if (after) after(out); else render();
    } catch (e) {
      say(t("failed", { why: e.message }));
    }
  }

  function shown() {
    const q = state.q.toLowerCase();
    return items.filter((i) => {
      if (state.project === "-") { if (i.project) return false; }
      else if (state.project && i.project !== state.project) return false;
      if (state.who === "mine" && !i.mine) return false;
      if (state.who === "-" && i.assignees.length) return false;
      if (state.who && !["mine", "-"].includes(state.who) && !i.assignees.some((a) => a.toLowerCase() === state.who.toLowerCase())) return false;
      if (q && !i.title.toLowerCase().includes(q)) return false;
      return true;
    });
  }

  function meta(i) {
    const late = i.due && i.status !== "done" && i.status !== "dropped" && i.due < ws.today;
    return h("div", { class: "meta" },
      i.assignees.length ? h("span", {}, "@" + i.assignees.join(", @")) : null,
      i.due ? h("span", { class: late ? "late" : "" }, late ? t("late", { d: short(i.due) }) : t("due", { d: short(i.due) })) : null,
      i.starts ? h("span", {}, t("meeting", { at: short(i.starts.slice(0, 10)) + " " + i.starts.slice(11, 16) })) : null,
      i.priority !== "normal" ? h("span", { class: "badge" }, t(i.priority)) : null,
      i.project_name && !state.project ? h("span", {}, "#" + i.project_name) : null,
      i.parent ? h("span", {}, "↳") : null,
      ...i.labels.map((l) => h("span", { class: "badge" }, l)));
  }

  function bar(i) {
    return i.progress && i.progress < 100 ? h("div", { class: "bar" }, h("span", { style: `width:${i.progress}%` })) : null;
  }

  function card(i) {
    const c = h("div", { class: `card pri-${i.priority}`, draggable: can.write ? "true" : null, onclick: () => open(i.id) },
      h("div", { class: "t" }, i.title), meta(i), bar(i));
    c.addEventListener("dragstart", (e) => e.dataTransfer.setData("text/plain", i.id));
    return c;
  }

  function board() {
    document.body.classList.add("wide");
    const all = shown();
    const grid = h("div", { class: "board" });
    for (const status of COLUMNS) {
      const mine = all.filter((i) => i.status === status);
      const col = h("section", { class: "col" }, h("h2", {}, h("span", {}, t(status)), h("span", {}, String(mine.length))));
      if (can.write) {
        col.addEventListener("dragover", (e) => { e.preventDefault(); col.classList.add("drop"); });
        col.addEventListener("dragleave", () => col.classList.remove("drop"));
        col.addEventListener("drop", (e) => {
          e.preventDefault();
          col.classList.remove("drop");
          const id = e.dataTransfer.getData("text/plain");
          const item = items.find((x) => x.id === id);
          if (item && item.status !== status) act(() => okbot.call("work.update", { id, status }));
        });
      }
      for (const i of mine) col.append(card(i));
      grid.append(col);
    }
    return grid;
  }

  function rows() {
    document.body.classList.remove("wide");
    const all = shown().filter((i) => !i.parent);
    const ul = h("ul", { class: "list" });
    const row = (i, sub) => {
      const li = h("li", { class: `click ${sub ? "sub" : ""} ${["done", "dropped"].includes(i.status) ? "done" : ""}`, onclick: () => open(i.id) },
        h("div", { class: "t" }, i.title), meta(i), h("div", { class: "actions" }, h("span", { class: "badge" }, t(i.status))), bar(i));
      ul.append(li);
    };
    for (const i of all) {
      row(i, false);
      for (const s of shown().filter((x) => x.parent === i.id)) row(s, true);
    }
    return ul;
  }

  function render() {
    $("filters").hidden = false;
    $("add").hidden = !can.write;
    $("tabs").replaceChildren(...["board", "list", "decisions"].map((tab) =>
      h("button", { type: "button", class: state.tab === tab ? "on" : "", onclick: () => { state.tab = tab; render(); } }, t(tab))));
    if (state.tab === "decisions") {
      $("filters").hidden = true;
      $("add").hidden = true;
      decisions();
      return;
    }
    const all = shown();
    say(all.length ? t("count", { n: all.length }) : t("empty"));
    $("main").replaceChildren(state.tab === "board" ? board() : rows());
  }

  async function decisions() {
    document.body.classList.remove("wide");
    say(t("loading"));
    try {
      const out = await okbot.call("workspace.decisions");
      say(out.items.length ? "" : t("noDecisions"));
      $("main").replaceChildren(h("ul", { class: "list" }, ...out.items.map((d) =>
        h("li", { class: "single" }, h("div", { class: "t" }, d.text),
          h("div", { class: "meta" }, h("span", {}, okbot.when(d.at, me.timezone)), h("span", {}, d.by),
            d.project_name ? h("span", {}, "#" + d.project_name) : null)))));
    } catch (e) {
      say(t("failed", { why: e.message }));
    }
  }

  async function open(id) {
    say(t("loading"));
    let i;
    try { i = await okbot.call("work.get", { id }); } catch (e) { say(t("notFound")); return; }
    say("");
    document.body.classList.remove("wide");
    $("filters").hidden = true;
    $("add").hidden = true;
    $("tabs").replaceChildren(h("a", { class: "back", onclick: () => render() }, t("back")));
    const field = (label, input) => h("label", {}, h("span", {}, label), input);
    const ro = !can.write;
    const title = h("input", { value: i.title, maxlength: 200, required: true, disabled: ro });
    const desc = h("textarea", { rows: 4, maxlength: 8000, disabled: ro });
    desc.value = i.description ?? "";
    const status = h("select", { disabled: ro });
    for (const s of STATUSES) option(status, s, t(s));
    status.value = i.status;
    const progress = h("input", { type: "number", min: 0, max: 100, step: 5, value: i.progress ?? "", disabled: ro });
    const priority = h("select", { disabled: ro });
    for (const p of PRIORITIES) option(priority, p, t(p));
    priority.value = i.priority;
    const who = h("input", { value: i.assignees.join(", "), list: "members", disabled: ro });
    const due = h("input", { type: "date", value: i.due ?? "", disabled: ro });
    const starts = h("input", { type: "datetime-local", value: i.starts ?? "", disabled: ro });
    const labels = h("input", { value: i.labels.join(", "), disabled: ro });
    const comment = h("input", { maxlength: 300, disabled: ro });
    const parent = i.parent ? items.find((x) => x.id === i.parent) : null;
    const form = h("form", { class: "edit", onsubmit: (e) => {
      e.preventDefault();
      const change = { id: i.id };
      if (title.value.trim() !== i.title) change.title = title.value.trim();
      if (desc.value !== (i.description ?? "")) change.description = desc.value;
      if (status.value !== i.status) change.status = status.value;
      const p = progress.value === "" ? null : Number(progress.value);
      if (p !== (i.progress ?? null)) change.progress = p;
      if (priority.value !== i.priority) change.priority = priority.value;
      if (who.value !== i.assignees.join(", ")) change.assignees = list(who.value);
      if (due.value !== (i.due ?? "")) change.due = due.value || null;
      if (starts.value !== (i.starts ?? "")) change.starts = starts.value || null;
      if (labels.value !== i.labels.join(", ")) change.labels = list(labels.value);
      if (comment.value.trim()) change.comment = comment.value.trim();
      act(() => okbot.call("work.update", change), () => open(i.id));
    } },
      h("div", { class: "t" }, i.title),
      parent ? h("a", { class: "back", onclick: () => open(parent.id) }, t("subtaskOf", { title: parent.title })) : null,
      i.project_name ? h("p", { class: "hint" }, `${t("project")}: #${i.project_name}`) : null,
      field(t("fTitle"), title), field(t("fDesc"), desc),
      h("div", { class: "row" }, field(t("fStatus"), status), field(t("fProgress"), progress), field(t("fPriority"), priority), field(t("fDue"), due)),
      field(t("fWho"), who), field(t("fLabels"), labels), field(t("fStarts"), starts),
      i.spec ? h("p", { class: "hint" }, t("spec", { id: i.spec })) : null,
      can.write ? field(t("fComment"), comment) : null,
      can.write ? h("div", { class: "row" },
        h("button", { type: "submit", class: "primary" }, t("save")),
        h("button", { type: "button", onclick: async () => {
          if (await okbot.confirm(t("sureDelete", { title: i.title }))) act(() => okbot.call("work.delete", { id: i.id }));
        } }, t("del"))) : null);
    const members = h("datalist", { id: "members" }, ...ws.members.map((m) => h("option", { value: m })));
    const subs = h("ul", { class: "list" }, ...i.subtasks.map((s) =>
      h("li", { class: `click ${["done", "dropped"].includes(s.status) ? "done" : ""}`, onclick: () => open(s.id) },
        h("div", { class: "t" }, s.title), meta(s), h("div", { class: "actions" }, h("span", { class: "badge" }, t(s.status))))));
    const subTitle = h("input", { class: "grow", maxlength: 200, placeholder: t("addSub") });
    const addSub = !i.parent && can.write ? h("form", { onsubmit: (e) => {
      e.preventDefault();
      if (!subTitle.value.trim()) return;
      act(() => okbot.call("work.create", { title: subTitle.value.trim(), parent: i.id }), () => open(i.id));
    } }, subTitle, h("button", { type: "submit" }, t("add"))) : null;
    const history = h("ul", { class: "history" }, ...[...i.history].reverse().map((e) =>
      h("li", {}, `${okbot.when(e.at, me.timezone)} · ${e.by} · ${e.text}`)));
    $("main").replaceChildren(form, members,
      !i.parent ? h("h2", { class: "day" }, t("subtasks")) : null, !i.parent ? subs : null, addSub,
      h("h2", { class: "day" }, t("history")), history);
  }

  async function load() {
    const out = await okbot.call("work.list");
    items = out.items;
  }

  function filters() {
    $("q").placeholder = t("search");
    option($("project"), "", t("allProjects"));
    option($("project"), "-", t("general"));
    for (const p of ws.projects) option($("project"), p.key, "#" + p.name);
    $("project").value = state.project;
    option($("who"), "", t("anyone"));
    option($("who"), "mine", t("mine"));
    option($("who"), "-", t("nobody"));
    for (const m of ws.members) option($("who"), m, m);
    $("who").value = state.who;
    let timer;
    $("q").oninput = () => { clearTimeout(timer); timer = setTimeout(() => { state.q = $("q").value.trim(); render(); }, 200); };
    $("project").onchange = () => { state.project = $("project").value; render(); };
    $("who").onchange = () => { state.who = $("who").value; render(); };
    $("filters").onsubmit = (e) => e.preventDefault();
  }

  function addForm() {
    $("new-title").placeholder = t("newTitle");
    option($("new-who"), "", t("assignee"));
    for (const m of ws.members) option($("new-who"), m, m);
    $("add-button").textContent = t("add");
    $("add").onsubmit = (e) => {
      e.preventDefault();
      const title = $("new-title").value.trim();
      if (!title) return;
      const project = state.project && state.project !== "-" ? ws.projects.find((p) => p.key === state.project)?.name : undefined;
      act(async () => {
        await okbot.call("work.create", {
          title, project, due: $("new-due").value || undefined,
          assignees: $("new-who").value ? [$("new-who").value] : [],
        });
        $("new-title").value = "";
        $("new-due").value = "";
      });
    };
  }

  let me = null;
  async function start() {
    $("title").textContent = t("title");
    me = await okbot.me();
    ws = await okbot.call("workspace.get");
    okbot.setTitle(ws.name);
    $("title").textContent = ws.name;
    can.write = me.permissions.includes("workspace:write") && ws.state === "active";
    if (!state.project && ws.here) state.project = ws.here;
    await load();
    const openCount = items.filter((i) => !["done", "dropped"].includes(i.status)).length;
    $("where").textContent = ws.state === "active"
      ? t("where", { name: ws.name, n: openCount, today: ws.today })
      : t("paused", { state: ws.state });
    filters();
    if (can.write) addForm();
    if (okbot.view.path === "/item" && okbot.view.params.id) await open(okbot.view.params.id);
    else render();
  }
  start().catch((e) => say(t("failed", { why: e.message })));
})();
