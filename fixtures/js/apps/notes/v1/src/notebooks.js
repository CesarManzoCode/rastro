"use strict";

const MAX_DEPTH = 4;

function depthOf(notebook) {
  return notebook.parent ? depthOf(notebook.parent) + 1 : 0;
}

function nest(parent, child) {
  const depth = depthOf(parent) + 1;
  if (depth > MAX_DEPTH) {
    throw new RangeError(`notebook ${child.name} nesting ${depth} exceeds ${MAX_DEPTH}`);
  }
  child.parent = parent;
  parent.children.push(child);
  return depth;
}

function createNotebook(name, notes = []) {
  return { name, notes, children: [], parent: null };
}

function createPath(root, names) {
  let current = root;
  for (const name of names) {
    const child = createNotebook(name);
    nest(current, child);
    current = child;
  }
  return current;
}

function moveNotebook(notebook, target) {
  if (notebook.parent) {
    notebook.parent.children = notebook.parent.children.filter((child) => child !== notebook);
  }
  return nest(target, notebook);
}

module.exports = { createNotebook, createPath, moveNotebook };
