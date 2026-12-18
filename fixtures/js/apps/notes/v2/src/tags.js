// Notes service, release 2.
//
// Notes, notebooks, sharing and sync. Changes are published on the workspace event bus
// so the sync and search indexes stay current.

"use strict";

const { ValidationError } = require("./errors");

const TAG_PATTERN = /^[a-z0-9-]{1,24}$/;

const slugify = (text) =>
  String(text)
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-|-$/g, "");

function suggestTag(text) {
  const slug = slugify(text).slice(0, 24);
  return TAG_PATTERN.test(slug) ? slug : null;
}

function addTag(note, tag) {
  if (!TAG_PATTERN.test(tag)) {
    throw new ValidationError(`tag "${tag}" is not allowed`);
  }
  if (!note.tags.includes(tag)) {
    note.tags.push(tag);
  }
  return note.tags;
}

function importTags(note, tags) {
  for (const tag of tags) {
    addTag(note, tag.trim());
  }
  return note.tags;
}

function renameTag(store, from, to) {
  const lowered = to.toLowerCase();
  if (lowered !== to || /[^a-z0-9-]/.test(to)) {
    throw new ValidationError(`tag "${to}" is not allowed`);
  }
  let renamed = 0;
  for (const note of store.all()) {
    const index = note.tags.indexOf(from);
    if (index >= 0) {
      note.tags[index] = to;
      renamed += 1;
    }
  }
  return renamed;
}

function mergeTags(store, sources, target) {
  return sources.reduce((count, source) => count + renameTag(store, source, target), 0);
}

module.exports = { addTag, importTags, renameTag, mergeTags, suggestTag, slugify };
