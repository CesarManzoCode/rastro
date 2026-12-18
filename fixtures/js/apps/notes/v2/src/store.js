// Notes service, release 2.
//
// Notes, notebooks, sharing and sync. Changes are published on the workspace event bus
// so the sync and search indexes stay current.

"use strict";

const { NotFoundError, ConflictError } = require("./errors");

class NoteStore {
  constructor(owner, bus) {
    this.owner = owner;
    this.bus = bus;
    this.notes = new Map();
    this.nextId = 1;
  }

  pinned() {
    return this.all().filter((note) => note.pinned);
  }

  create(title, body) {
    const note = { id: this.nextId, title, body, tags: [], rev: 1, attachments: [], pinned: false };
    this.nextId += 1;
    this.notes.set(note.id, note);
    this.bus.emit("note.saved", note);
    return note;
  }

  get(id) {
    const note = this.notes.get(id);
    if (!note) {
      throw new NotFoundError(`note ${id} not found`);
    }
    return note;
  }

  open(id) {
    const note = this.get(id);
    return { ...note, openedBy: this.owner };
  }

  update(id, body, baseRev) {
    const note = this.get(id);
    if (note.rev > baseRev) {
      throw new ConflictError(`note ${id} changed on server (rev ${note.rev} > ${baseRev})`);
    }
    note.body = body;
    note.rev += 1;
    this.bus.emit("note.saved", note);
    return note;
  }

  remove(id) {
    const note = this.get(id);
    this.notes.delete(id);
    return note;
  }

  all() {
    return [...this.notes.values()];
  }
}

class Trash {
  constructor(store) {
    this.store = store;
    this.deleted = new Map();
  }

  discard(id) {
    const note = this.store.remove(id);
    this.deleted.set(id, note);
    return note;
  }

  restore(id) {
    const note = this.deleted.get(id);
    if (!note) {
      throw new NotFoundError(`note ${id} not found`);
    }
    this.deleted.delete(id);
    this.store.notes.set(id, note);
    this.store.bus.emit("note.restored", { id });
    return note;
  }

  restoreMany(ids) {
    return ids.map((id) => this.restore(id));
  }
}

module.exports = { NoteStore, Trash };
