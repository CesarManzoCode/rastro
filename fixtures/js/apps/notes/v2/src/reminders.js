// Notes service, release 2.
//
// Notes, notebooks, sharing and sync. Changes are published on the workspace event bus
// so the sync and search indexes stay current.

"use strict";

const REMIND_PATTERN = /remind me at (\S+)/i;

function scheduleReminder(note, iso, now) {
  if (iso <= now) {
    throw new RangeError(`reminder for note ${note.id} at ${iso} is in the past`);
  }
  note.reminder = iso;
  return { note: note.id, at: iso };
}

function scheduleFromText(note, text, now) {
  const match = REMIND_PATTERN.exec(text);
  return match ? scheduleReminder(note, match[1], now) : null;
}

module.exports = { scheduleReminder, scheduleFromText };
