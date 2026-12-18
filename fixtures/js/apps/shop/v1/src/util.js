"use strict";

const { ValidationError } = require("./errors");

const EMAIL_PATTERN = /^[^@\s]+@[^@\s]+\.[a-z]{2,}$/i;
const URL_PATTERN = /^(https?):\/\/([^/\s]+)(\/\S*)?$/;

function formatMoney(cents, currency = "USD") {
  const sign = cents < 0 ? "-" : "";
  const abs = Math.abs(cents);
  return `${sign}${currency} ${Math.floor(abs / 100)}.${String(abs % 100).padStart(2, "0")}`;
}

function requireEmail(email) {
  const value = String(email || "").trim();
  if (!EMAIL_PATTERN.test(value)) {
    throw new ValidationError(`invalid email: ${value}`);
  }
  return value.toLowerCase();
}

function parseQuantity(raw, sku) {
  const qty = Number.parseInt(raw, 10);
  if (!Number.isInteger(qty) || qty < 1 || qty > 99) {
    throw new RangeError(`quantity ${raw} out of range for ${sku}`);
  }
  return qty;
}

function normalizeUrl(url) {
  const match = URL_PATTERN.exec(String(url));
  if (!match) {
    throw new TypeError(`invalid callback URL: ${url}`);
  }
  return `${match[1]}://${match[2].toLowerCase()}${match[3] || "/"}`;
}

module.exports = { formatMoney, requireEmail, parseQuantity, normalizeUrl };
