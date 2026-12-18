// Notes service, release 2.
//
// Notes, notebooks, sharing and sync. Changes are published on the workspace event bus
// so the sync and search indexes stay current.

"use strict";

class EventBus {
  constructor() {
    this.handlers = new Map();
    this.history = [];
  }

  on(topic, handler) {
    const list = this.handlers.get(topic) || [];
    list.push(handler);
    this.handlers.set(topic, list);
    return () => this.handlers.set(topic, (this.handlers.get(topic) || []).filter((h) => h !== handler));
  }

  emit(topic, payload) {
    this.history.push({ topic, payload });
    for (const handler of this.handlers.get(topic) || []) {
      handler(payload);
    }
    return this.history.length;
  }

  count(topic) {
    return this.history.filter((entry) => entry.topic === topic).length;
  }
}

const createIndexer = (bus) => {
  const words = new Map();
  bus.on("note.saved", (note) => {
    for (const word of String(note.body).toLowerCase().split(/\W+/).filter(Boolean)) {
      words.set(word, (words.get(word) || 0) + 1);
    }
  });
  return { frequency: (word) => words.get(word) || 0 };
};

module.exports = { EventBus, createIndexer };
