// Notes service, release 2.
//
// Notes, notebooks, sharing and sync. Changes are published on the workspace event bus
// so the sync and search indexes stay current.

"use strict";

const { QuotaError } = require("./errors");

class QuotaTracker {
  constructor(limits) {
    this.limits = limits;
    this.used = new Map();
  }

  remaining(user) {
    const limit = this.limits[user] || this.limits.default;
    return limit - (this.used.get(user) || 0);
  }

  charge(user, megabytes) {
    const used = (this.used.get(user) || 0) + megabytes;
    const limit = this.limits[user] || this.limits.default;
    if (used > limit) {
      throw new QuotaError(`user ${user} exceeded quota: ${used} of ${limit} MB`);
    }
    this.used.set(user, used);
    return limit - used;
  }
}

function attachFile(quota, user, note, file) {
  quota.charge(user, file.megabytes);
  note.attachments.push(file.name);
  return note.attachments.length;
}

module.exports = { QuotaTracker, attachFile };
