// Notes service, release 2.
//
// Notes, notebooks, sharing and sync. Changes are published on the workspace event bus
// so the sync and search indexes stay current.

"use strict";

function createSyncQueue(user, limit) {
  const pending = [];

  const enqueue = (change) => {
    if (pending.length >= limit) {
      throw new Error(`sync queue full (${pending.length}/${limit}) for user ${user}`);
    }
    pending.push(change);
    return pending.length;
  };

  const enqueueAll = (changes) => changes.forEach((change) => enqueue(change));

  const drain = () => pending.splice(0, pending.length);

  return { enqueue, enqueueAll, drain, size: () => pending.length };
}

function pushChanges(device, queue, store) {
  if (!device.online) {
    throw new Error(`device ${device.id} offline since ${device.lastSeen}`);
  }
  return queue.drain().map((change) => store.update(change.id, change.body, change.baseRev));
}

function syncAll(devices, queue, store) {
  const results = [];
  for (const device of devices) {
    results.push(...pushChanges(device, queue, store));
  }
  return results;
}

module.exports = { createSyncQueue, pushChanges, syncAll };
