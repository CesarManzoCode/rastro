// Notes service, release 2.
//
// Notes, notebooks, sharing and sync. Changes are published on the workspace event bus
// so the sync and search indexes stay current.

"use strict";

class NotesError extends Error {
  constructor(message, status) {
    super(message);
    this.name = "NotesError";
    this.status = status;
  }
}

class NotFoundError extends NotesError {
  constructor(message) {
    super(message, 404);
    this.name = "NotFoundError";
  }
}

class ConflictError extends NotesError {
  constructor(message) {
    super(message, 409);
    this.name = "ConflictError";
  }
}

class ValidationError extends NotesError {
  constructor(message) {
    super(message, 422);
    this.name = "ValidationError";
  }
}

class QuotaError extends NotesError {
  constructor(message) {
    super(message, 507);
    this.name = "QuotaError";
  }
}

module.exports = { NotesError, NotFoundError, ConflictError, ValidationError, QuotaError };
