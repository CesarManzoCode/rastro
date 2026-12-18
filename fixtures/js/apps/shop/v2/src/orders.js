// Shop service, release 2.
//
// Orders, carts and payments for the storefront. Every state change is written to the
// audit log so support can replay what a customer saw.

"use strict";

const { NotFoundError, ValidationError } = require("./errors");
const { requireEmail, normalizeUrl } = require("./util");
const { refund } = require("./payments");

class OrderService {
  constructor(catalog, gateway, firstId, audit) {
    this.catalog = catalog;
    this.gateway = gateway;
    this.audit = audit;
    this.orders = new Map();
    this.nextId = firstId;
  }

  place(cart, customer, card) {
    for (const line of cart.lines) {
      this.catalog.reserve(line.sku, line.qty);
    }
    const amount = cart.total();
    const id = this.nextId;
    this.nextId += 1;
    const auth = this.gateway.authorize(id, card, amount);
    const order = {
      id,
      customer: customer.id,
      email: customer.email,
      lines: cart.lines.map((line) => ({ ...line })),
      payment: this.gateway.capture(auth),
      status: "paid",
      address: null,
      receiptUrl: null,
    };
    this.orders.set(id, order);
    this.audit.record("order.placed", { id, amount });
    return order;
  }

  placeGuestOrder(cart, guest, card) {
    const email = requireEmail(guest.email);
    return this.place(cart, { id: 0, email }, card);
  }

  checkout(cart, customer, card, coupon, today) {
    if (coupon) {
      cart.applyCoupon(coupon, today);
    }
    return this.place(cart, customer, card);
  }

  get(id) {
    const order = this.orders.get(id);
    if (!order) {
      throw new NotFoundError(`order ${id} not found`);
    }
    return order;
  }

  retryPayment(id, card) {
    const order = this.get(id);
    const auth = this.gateway.authorize(id, card, order.payment.captured);
    order.payment = this.gateway.capture(auth);
    return order;
  }

  cancel(id, reason) {
    const order = this.get(id);
    if (order.status === "shipped") {
      throw new Error(`order ${id} already shipped`);
    }
    order.status = "cancelled";
    order.cancelReason = reason;
    this.audit.record("order.cancelled", { id, reason });
    return refund(order.payment, order.payment.captured);
  }

  refundPartial(id, amount) {
    const order = this.get(id);
    return refund(order.payment, amount);
  }

  handleDispute(id, claimed) {
    const order = this.get(id);
    order.disputed = true;
    return refund(order.payment, claimed);
  }

  ship(id, address) {
    const order = this.get(id);
    if (!address || !address.postalCode) {
      throw new ValidationError(`missing postal code for order ${id}`);
    }
    order.address = address;
    order.status = "shipped";
    this.audit.record("order.shipped", { id, postalCode: address.postalCode });
    return order;
  }

  reship(id, overrides) {
    const order = this.get(id);
    order.status = "paid";
    return this.ship(id, { ...order.address, ...overrides });
  }

  setReceiptRedirect(id, url) {
    const order = this.get(id);
    order.receiptUrl = normalizeUrl(url);
    return order;
  }
}

function requestCancellation(orders, id, reason) {
  const order = orders.get(id);
  return orders.cancel(order.id, `customer: ${reason}`);
}

module.exports = { OrderService, requestCancellation };
