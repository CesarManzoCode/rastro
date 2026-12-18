// Shop service, release 2.
//
// Orders, carts and payments for the storefront. Every state change is written to the
// audit log so support can replay what a customer saw.

"use strict";

function createAuditLog(service) {
  const entries = [];
  let sequence = 0;

  const record = (kind, payload) => {
    sequence += 1;
    entries.push({ seq: sequence, service, kind, payload });
    return sequence;
  };

  const since = (seq) => entries.filter((entry) => entry.seq > seq);

  const countBy = (kind) => entries.reduce((total, entry) => total + (entry.kind === kind ? 1 : 0), 0);

  return { record, since, countBy, size: () => entries.length };
}

function describeEntry(entry) {
  const details = Object.entries(entry.payload || {})
    .map(([key, value]) => `${key}=${value}`)
    .join(" ");
  return `#${entry.seq} ${entry.service}.${entry.kind} ${details}`.trim();
}

module.exports = { createAuditLog, describeEntry };
