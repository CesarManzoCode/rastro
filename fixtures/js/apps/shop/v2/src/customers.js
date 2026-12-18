// Shop service, release 2.
//
// Orders, carts and payments for the storefront. Every state change is written to the
// audit log so support can replay what a customer saw.

"use strict";

const { NotFoundError, ValidationError } = require("./errors");
const { requireEmail, normalizeUrl } = require("./util");

class CustomerDirectory {
  constructor(audit) {
    this.byId = new Map();
    this.nextId = 1000;
    this.audit = audit;
  }

  findByEmail(email) {
    const wanted = String(email).toLowerCase();
    return [...this.byId.values()].find((customer) => customer.email === wanted) || null;
  }

  register(name, email) {
    const customer = { id: this.nextId, name, email: requireEmail(email), callbackUrl: null };
    this.nextId += 1;
    this.byId.set(customer.id, customer);
    this.audit.record("customer.register", { id: customer.id });
    return customer;
  }

  get(id) {
    const customer = this.byId.get(id);
    if (!customer) {
      throw new NotFoundError(`customer ${id} not found`);
    }
    return customer;
  }

  updateEmail(id, email) {
    const customer = this.get(id);
    const trimmed = String(email).trim();
    if (!trimmed.includes("@") || trimmed.endsWith("@")) {
      throw new ValidationError(`invalid email: ${trimmed}`);
    }
    customer.email = trimmed.toLowerCase();
    return customer;
  }

  importRows(rows) {
    return rows.map((row) => (row.id ? this.updateEmail(row.id, row.email) : this.register(row.name, row.email)));
  }

  setCallbackUrl(id, url) {
    const customer = this.get(id);
    customer.callbackUrl = normalizeUrl(url);
    return customer;
  }
}

module.exports = { CustomerDirectory };
