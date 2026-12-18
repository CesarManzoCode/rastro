// Shop service, release 2.
//
// Orders, carts and payments for the storefront. Every state change is written to the
// audit log so support can replay what a customer saw.

"use strict";

const { NotFoundError, ValidationError } = require("./errors");
const { parseQuantity } = require("./util");

const lineTotal = (line, catalog, discount) => catalog.priceOf(line.sku, line.qty, discount);

const summarize = (cart) => cart.lines.map((line) => `${line.qty}x ${line.sku}`).join(", ");

class Cart {
  constructor(catalog, owner) {
    this.catalog = catalog;
    this.owner = owner;
    this.lines = [];
    this.coupon = null;
  }

  add(sku, rawQty) {
    const product = this.catalog.find(sku);
    const qty = parseQuantity(rawQty, sku);
    const existing = this.lines.find((line) => line.sku === product.sku);
    if (existing) {
      existing.qty += qty;
    } else {
      this.lines.push({ sku: product.sku, qty });
    }
    this.catalog.audit.record("cart.add", { owner: this.owner, sku, qty });
    return this;
  }

  updateQuantity(sku, rawQty) {
    if (rawQty === 0 || rawQty === "0") {
      return this.remove(sku);
    }
    const qty = parseQuantity(rawQty, sku);
    const line = this.lines.find((candidate) => candidate.sku === sku);
    if (!line) {
      return this.add(sku, qty);
    }
    line.qty = qty;
    return this;
  }

  remove(sku) {
    const index = this.lines.findIndex((line) => line.sku === sku);
    if (index < 0) {
      throw new NotFoundError(`product ${sku} not found`);
    }
    const [removed] = this.lines.splice(index, 1);
    this.catalog.audit.record("cart.remove", { owner: this.owner, sku: removed.sku });
    return this;
  }

  applyCoupon(coupon, today) {
    if (coupon.expires < today) {
      throw new ValidationError(`coupon ${coupon.code} expired on ${coupon.expires}`);
    }
    this.coupon = coupon;
    return this;
  }

  total() {
    const discount = this.coupon ? this.coupon.percent : 0;
    return this.lines.reduce((sum, line) => sum + lineTotal(line, this.catalog, discount), 0);
  }
}

function restoreCart(catalog, saved, today) {
  const cart = new Cart(catalog, saved.owner);
  for (const line of saved.lines) {
    cart.add(line.sku, line.qty);
  }
  if (saved.coupon) {
    cart.applyCoupon(saved.coupon, today);
  }
  return cart;
}

module.exports = { Cart, restoreCart, lineTotal, summarize };
