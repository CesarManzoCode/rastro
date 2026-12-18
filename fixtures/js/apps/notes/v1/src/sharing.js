"use strict";

const { ValidationError } = require("./errors");

class ShareService {
  constructor(blockedDomains) {
    this.blockedDomains = new Set(blockedDomains);
    this.grants = [];
  }

  invite(note, email) {
    const domain = email.slice(email.indexOf("@") + 1);
    if (!email.includes("@") || this.blockedDomains.has(domain)) {
      throw new ValidationError(`cannot share with ${email}`);
    }
    this.grants.push({ note: note.id, email });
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
