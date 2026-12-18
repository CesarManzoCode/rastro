// Notes service, release 2.
//
// Notes, notebooks, sharing and sync. Changes are published on the workspace event bus
// so the sync and search indexes stay current.

"use strict";

const { NoteStore, Trash } = require("./store");
const { addTag, importTags, renameTag, mergeTags } = require("./tags");
const { render, extractLinks, previewNote } = require("./markdown");
const { ShareService } = require("./sharing");
const { createSyncQueue, pushChanges, syncAll } = require("./sync");
const { search, suggest } = require("./search");
const { QuotaTracker, attachFile } = require("./quota");
const { createNotebook, createPath, moveNotebook } = require("./notebooks");
const { exportNote, exportAll } = require("./exporter");
const { scheduleReminder, scheduleFromText } = require("./reminders");
const { EventBus, createIndexer } = require("./events");

const NOW = "2026-12-01T00:00:00Z";
const QUEUE_LIMIT = 3;

function createWorkspace(param) {
  const bus = new EventBus();
  const indexer = createIndexer(bus);
  const store = new NoteStore(`user-${param}`, bus);
  store.create("Groceries", "- milk\n- coffee\n\nSee [list](https://notes.example/l/1)");
  store.create("Roadmap", "# Q1\n\n## Search\n\nShip [search](/docs/search) first");
  store.create("Journal", "Quiet day.");
  for (const note of store.all()) {
    addTag(note, "work");
  }
  return {
    store,
    trash: new Trash(store),
    sharing: new ShareService(["blocked.example"], bus),
    bus,
    indexer,
    quota: new QuotaTracker({ default: 100 }),
    user: `user-${param}`,
  };
}

const route = (param) => param % 2;
const missingNoteId = (param) => 700 + param;
const badTag = (param) => `Urgent ${param}!`;
const badLink = (param) => `ftp://notes${param}.example`;

function notebookOf(workspace, name) {
  return createNotebook(name, workspace.store.all());
}

const cases = [
  {
    id: "store-get-missing",
    bug: "notes.store.get-missing",
    run(param) {
      const ws = createWorkspace(param);
      if (route(param) === 0) {
        return ws.store.open(missingNoteId(param));
      }
      return previewNote(ws.store, missingNoteId(param));
    },
  },
  {
    id: "store-save-conflict",
    bug: "notes.store.save-conflict",
    run(param) {
      const ws = createWorkspace(param);
      const note = ws.store.get(1);
      for (let i = 0; i < param; i += 1) {
        ws.store.update(note.id, `${note.body}\nedit ${i}`, note.rev);
      }
      const stale = { id: note.id, body: "offline edit", baseRev: 0 };
      if (route(param) === 0) {
        return ws.store.update(stale.id, stale.body, stale.baseRev);
      }
      const queue = createSyncQueue(ws.user, QUEUE_LIMIT);
      queue.enqueue(stale);
      return pushChanges({ id: `dev-${param}`, online: true, lastSeen: NOW }, queue, ws.store);
    },
  },
  {
    id: "trash-restore-missing",
    bug: "notes.trash.restore-missing",
    run(param) {
      const ws = createWorkspace(param);
      ws.trash.discard(3);
      if (route(param) === 0) {
        return ws.trash.restore(missingNoteId(param));
      }
      return ws.trash.restoreMany([3, missingNoteId(param)]);
    },
  },
  {
    id: "tags-invalid",
    bug: "notes.tags.invalid",
    run(param) {
      const ws = createWorkspace(param);
      const note = ws.store.get(2);
      if (route(param) === 0) {
        return addTag(note, badTag(param));
      }
      return importTags(note, ["planning", ` ${badTag(param)} `]);
    },
  },
  {
    id: "tags-rename",
    bug: "notes.tags.rename",
    run(param) {
      const ws = createWorkspace(param);
      if (route(param) === 0) {
        return renameTag(ws.store, "work", badTag(param));
      }
      return mergeTags(ws.store, ["work", "home"], badTag(param));
    },
  },
  {
    id: "sharing-invite-email",
    bug: "notes.sharing.invite-email",
    run(param) {
      const ws = createWorkspace(param);
      const email = `guest${param}@blocked.example`;
      if (route(param) === 0) {
        return ws.sharing.invite(ws.store.get(1), email);
      }
      return ws.sharing.inviteNotebook(notebookOf(ws, `shared-${param}`), email);
    },
  },
  {
    id: "sharing-link-url",
    bug: "notes.sharing.link-url",
    run(param) {
      const ws = createWorkspace(param);
      if (route(param) === 0) {
        return ws.sharing.publishLink(ws.store.get(2), badLink(param));
      }
      return ws.sharing.publishNotebook(notebookOf(ws, `public-${param}`), badLink(param));
    },
  },
  {
    id: "markdown-heading-depth",
    bug: "notes.markdown.heading-depth",
    run(param) {
      const ws = createWorkspace(param);
      const text = `# Title\n\n${"#".repeat(6 + param)} Deep section ${param}\n\nBody`;
      if (route(param) === 0) {
        return render(text);
      }
      const note = ws.store.create(`Draft ${param}`, text);
      return previewNote(ws.store, note.id);
    },
  },
  {
    id: "markdown-link-target",
    bug: "notes.markdown.link-target",
    run(param) {
      const ws = createWorkspace(param);
      const text = `Mirror at [archive](${badLink(param)}) for note ${param}`;
      if (route(param) === 0) {
        return render(text);
      }
      ws.store.create(`Links ${param}`, text);
      return extractLinks(text);
    },
  },
  {
    id: "sync-queue-full",
    bug: "notes.sync.queue-full",
    run(param) {
      const ws = createWorkspace(param);
      const queue = createSyncQueue(ws.user, QUEUE_LIMIT + param);
      const changes = Array.from({ length: QUEUE_LIMIT + param + 1 }, (_, i) => ({ id: 1, body: `edit ${i}`, baseRev: 1 }));
      if (route(param) === 0) {
        for (const change of changes) {
          queue.enqueue(change);
        }
        return queue.size();
      }
      return queue.enqueueAll(changes);
    },
  },
  {
    id: "sync-device-offline",
    bug: "notes.sync.device-offline",
    run(param) {
      const ws = createWorkspace(param);
      const queue = createSyncQueue(ws.user, QUEUE_LIMIT);
      const device = { id: `dev-${param}`, online: false, lastSeen: `2026-11-0${param}T08:00:00Z` };
      if (route(param) === 0) {
        return pushChanges(device, queue, ws.store);
      }
      const laptop = { id: "laptop", online: true, lastSeen: NOW };
      return syncAll([laptop, device], queue, ws.store);
    },
  },
  {
    id: "search-query-too-long",
    bug: "notes.search.query-too-long",
    run(param) {
      const ws = createWorkspace(param);
      const query = `coffee ${"x".repeat(60 + param)}`;
      if (route(param) === 0) {
        return search(ws.store, query);
      }
      return suggest(ws.store, `  ${query}`);
    },
  },
  {
    id: "quota-exceeded",
    bug: "notes.quota.exceeded",
    run(param) {
      const ws = createWorkspace(param);
      const megabytes = 90 + 5 * param;
      ws.quota.charge(ws.user, 20);
      if (route(param) === 0) {
        return ws.quota.charge(ws.user, megabytes);
      }
      return attachFile(ws.quota, ws.user, ws.store.get(1), { name: `scan-${param}.pdf`, megabytes });
    },
  },
  {
    id: "notebooks-depth",
    bug: "notes.notebooks.depth",
    run(param) {
      const root = createNotebook("root");
      const names = Array.from({ length: 4 + param }, (_, i) => `nb-${param}-${i}`);
      if (route(param) === 0) {
        return createPath(root, names);
      }
      const leaf = createPath(root, names.slice(0, 4));
      return moveNotebook(createNotebook(`moved-${param}`), leaf);
    },
  },
  {
    id: "export-format",
    bug: "notes.export.format",
    run(param) {
      const ws = createWorkspace(param);
      const format = `pdf-v${param}`;
      if (route(param) === 0) {
        return exportNote(ws.store.get(1), format);
      }
      return exportAll(ws.store, format);
    },
  },
  {
    id: "reminders-past",
    bug: "notes.reminders.past",
    run(param) {
      const ws = createWorkspace(param);
      const note = ws.store.get(3);
      const at = `2026-0${param}-15T09:00:00Z`;
      if (route(param) === 0) {
        return scheduleReminder(note, at, NOW);
      }
      return scheduleFromText(note, `Call the bank, remind me at ${at} please`, NOW);
    },
  },
];

// Distinct bugs that throw the same type with the same message from different sites.
const twins = [
  ["notes.store.get-missing", "notes.trash.restore-missing"],
  ["notes.tags.invalid", "notes.tags.rename"],
  ["notes.sharing.link-url", "notes.markdown.link-target"],
];

module.exports = { cases, twins };
