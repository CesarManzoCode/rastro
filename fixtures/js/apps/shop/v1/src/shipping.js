"use strict";

const { NotFoundError } = require("./errors");

function createTracker() {
  const history = new Map();

  function record(id, status) {
    const entries = history.get(id) || [];
    entries.push({ status, seq: entries.length + 1 });
    history.set(id, entries);
    return entries.length;
  }

  function trackShipment(id) {
    const entries = history.get(id);
    if (!entries) {
      throw new NotFoundError(`order ${id} not found`);
    }
    return entries[entries.length - 1];
  }

  const latestFor = (ids) => ids.map((id) => trackShipment(id));

  return { record, trackShipment, latestFor };
}

module.exports = { createTracker };
