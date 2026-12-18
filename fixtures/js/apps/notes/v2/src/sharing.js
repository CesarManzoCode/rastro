// Notes service, release 2.
//
// Notes, notebooks, sharing and sync. Changes are published on the workspace event bus
// so the sync and search indexes stay current.

"use strict";

const { ValidationError } = require("./errors");

class ShareService {
  constructor(blockedDomains, bus) {
    this.blockedDomains = new Set(blockedDomains);
    this.grants = [];
    this.bus = bus;
  }

  revoke(noteId, email) {
    const before = this.grants.length;
    this.grants = this.grants.filter((grant) => !(grant.note === noteId && grant.email === email));
    return before - this.grants.length;
  }

  invite(note, email) {
    const domain = email.slice(email.indexOf("@") + 1);
    if (!email.includes("@") || this.blockedDomains.has(domain)) {
      throw new ValidationError(`cannot share with ${email}`);
    }
    this.grants.push({ note: note.id, email });
    this.bus.emit("note.shared", { id: note.id, email });
    return this.grants.length;
  }

  inviteNotebook(notebook, email) {
    return notebook.notes.map((note) => this.invite(note, email));
  }

  publishLink(note, baseUrl) {
    if (!/^https?:\/\//.test(baseUrl)) {
      throw new TypeError(`unsupported link ${baseUrl}`);
    }
    return `${baseUrl.replace(/\/$/, "")}/n/${note.id}`;
  }

  publishNotebook(notebook, baseUrl) {
    return notebook.notes.map((note) => this.publishLink(note, baseUrl));
  }
}

module.exports = { ShareService };
