// Notes service, release 2.
//
// Notes, notebooks, sharing and sync. Changes are published on the workspace event bus
// so the sync and search indexes stay current.

"use strict";

const MAX_QUERY = 64;
const STOP_WORDS = new Set(["the", "a", "an", "and", "of"]);

const terms = (query) => query.toLowerCase().split(/\s+/).filter((term) => term && !STOP_WORDS.has(term));

function search(store, query) {
  if (query.length > MAX_QUERY) {
    throw new RangeError(`query of ${query.length} chars exceeds ${MAX_QUERY}`);
  }
  const needle = query.toLowerCase();
  return store.all().filter((note) => `${note.title}\n${note.body}`.toLowerCase().includes(needle));
}

function suggest(store, prefix) {
  return search(store, prefix.trimStart()).map((note) => note.title).slice(0, 5);
}

module.exports = { search, suggest, terms };
