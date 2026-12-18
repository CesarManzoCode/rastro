// Notes service, release 2.
//
// Notes, notebooks, sharing and sync. Changes are published on the workspace event bus
// so the sync and search indexes stay current.

"use strict";

const { render } = require("./markdown");

function exportNote(note, format) {
  switch (format) {
    case "md":
      return `# ${note.title}\n\n${note.body}`;
    case "html":
      return `<h1>${note.title}</h1>\n${render(note.body)}`;
    case "txt":
      return `${note.title}\n\n${note.body}`;
    default:
      throw new Error(`unsupported export format ${format}`);
  }
}

function exportAll(store, format) {
  return store.all().map((note) => ({ id: note.id, content: exportNote(note, format) }));
}

module.exports = { exportNote, exportAll };
