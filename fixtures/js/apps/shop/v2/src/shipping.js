// Shop service, release 2.
//
// Orders, carts and payments for the storefront. Every state change is written to the
// audit log so support can replay what a customer saw.

"use strict";

const { NotFoundError } = require("./errors");

function createTracker(carrier = "local-post") {
  const history = new Map();
  const stamp = (status, seq) => ({ status, seq, carrier });

  function record(id, status) {
    const entries = history.get(id) || [];
    entries.push(stamp(status, entries.length + 1));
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
