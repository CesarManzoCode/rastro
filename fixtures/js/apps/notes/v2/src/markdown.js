// Notes service, release 2.
//
// Notes, notebooks, sharing and sync. Changes are published on the workspace event bus
// so the sync and search indexes stay current.

"use strict";

const MAX_HEADING = 6;
const ESCAPES = { "&": "&amp;", "<": "&lt;", ">": "&gt;" };

const escapeHtml = (text) => text.replace(/[&<>]/g, (ch) => ESCAPES[ch]);
const LINK_PATTERN = /\[([^\]]+)\]\(([^)]+)\)/g;

function renderLink(label, target) {
  if (!/^(https?:\/\/|#|\/)/.test(target)) {
    throw new TypeError(`unsupported link ${target}`);
  }
  return `<a href="${target}">${label}</a>`;
}

const renderInline = (text) => text.replace(LINK_PATTERN, (_match, label, target) => renderLink(label, target));

function renderLine(line, lineNo) {
  const heading = /^(#+)\s+(.*)$/.exec(line);
  if (heading) {
    const level = heading[1].length;
    if (level > MAX_HEADING) {
      throw new RangeError(`heading level ${level} at line ${lineNo}`);
    }
    return `<h${level}>${renderInline(heading[2])}</h${level}>`;
  }
  return line.trim() ? `<p>${renderInline(escapeHtml(line))}</p>` : "";
}

function render(text) {
  return text
    .split("\n")
    .map((line, index) => renderLine(line, index + 1))
    .filter(Boolean)
    .join("\n");
}

function extractLinks(text) {
  const links = [];
  for (const match of text.matchAll(LINK_PATTERN)) {
    links.push(renderLink(match[1], match[2]));
  }
  return links;
}

function previewNote(store, id) {
  const note = store.get(id);
  return render(note.body.split("\n").slice(0, 20).join("\n"));
}

module.exports = { render, renderLink, extractLinks, previewNote };
