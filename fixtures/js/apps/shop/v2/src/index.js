// Shop service, release 2.
//
// Orders, carts and payments for the storefront. Every state change is written to the
// audit log so support can replay what a customer saw.

"use strict";

const { Catalog, transferStock } = require("./catalog");
const { Cart, restoreCart } = require("./cart");
const { CustomerDirectory } = require("./customers");
const { OrderService, requestCancellation } = require("./orders");
const { makeGateway } = require("./payments");
const { createTracker } = require("./shipping");
const { listing, flashSale } = require("./promotions");
const { formatMoney } = require("./util");
const { createAuditLog } = require("./audit");

const TODAY = "2026-11-01";
const PRODUCTS = [
  { sku: "SKU-100", name: "Canvas tote", price: 1999, stock: 20 },
  { sku: "SKU-200", name: "Desk lamp", price: 4500, stock: 5 },
  { sku: "SKU-300", name: "Limited print", price: 1250, stock: 3 },
];
const GOOD_CARD = { last4: "4242" };
const ADDRESS = { city: "Lima", postalCode: "15001" };

function createShop(param) {
  const audit = createAuditLog(`shop-${param}`);
  const catalog = new Catalog(PRODUCTS, audit);
  const gateway = makeGateway({ prefix: "auth", declinedPrefixes: ["40"] });
  return {
    audit,
    catalog,
    gateway,
    customers: new CustomerDirectory(audit),
    orders: new OrderService(catalog, gateway, 5000 + param * 10, audit),
    tracker: createTracker(),
  };
}

const route = (param) => param % 2;
const missingSku = (param) => `SKU-9${param}`;
const badEmail = (param) => `buyer${param}@`;
const badCard = (param) => ({ last4: `40${String(param).padStart(2, "0")}` });

function quote(shop, sku, qty, discount) {
  return formatMoney(shop.catalog.priceOf(sku, qty, discount));
}

function newCustomer(shop, param) {
  return shop.customers.register(`Customer ${param}`, `customer${param}@example.com`);
}

function paidOrder(shop, param) {
  const customer = newCustomer(shop, param);
  const cart = new Cart(shop.catalog, customer.id).add("SKU-100", 2).add("SKU-200", 1);
  return shop.orders.place(cart, customer, GOOD_CARD);
}

const cases = [
  {
    id: "catalog-find-missing",
    bug: "shop.catalog.find-missing",
    run(param) {
      const shop = createShop(param);
      if (route(param) === 0) {
        return new Cart(shop.catalog, 1).add(missingSku(param), 1);
      }
      return quote(shop, missingSku(param), 1, 0);
    },
  },
  {
    id: "catalog-reserve-stock",
    bug: "shop.catalog.reserve-stock",
    run(param) {
      const shop = createShop(param);
      if (route(param) === 0) {
        const customer = newCustomer(shop, param);
        const cart = new Cart(shop.catalog, customer.id).add("SKU-300", 3 + param);
        return shop.orders.place(cart, customer, GOOD_CARD);
      }
      return transferStock(shop.catalog, "SKU-300", 3 + param, `warehouse-${param}`);
    },
  },
  {
    id: "cart-remove-missing",
    bug: "shop.cart.remove-missing",
    run(param) {
      const shop = createShop(param);
      const cart = new Cart(shop.catalog, 1).add("SKU-100", 1);
      if (route(param) === 0) {
        return cart.remove(missingSku(param));
      }
      return cart.updateQuantity(missingSku(param), 0);
    },
  },
  {
    id: "cart-coupon-expired",
    bug: "shop.cart.coupon-expired",
    run(param) {
      const shop = createShop(param);
      const coupon = { code: `SAVE${param}`, percent: 10, expires: `2026-0${param}-01` };
      if (route(param) === 0) {
        const customer = newCustomer(shop, param);
        const cart = new Cart(shop.catalog, customer.id).add("SKU-100", 1);
        return shop.orders.checkout(cart, customer, GOOD_CARD, coupon, TODAY);
      }
      const saved = { owner: 1, lines: [{ sku: "SKU-200", qty: 1 }], coupon };
      return restoreCart(shop.catalog, saved, TODAY);
    },
  },
  {
    id: "util-require-email",
    bug: "shop.util.require-email",
    run(param) {
      const shop = createShop(param);
      if (route(param) === 0) {
        return shop.customers.register(`Guest ${param}`, badEmail(param));
      }
      const cart = new Cart(shop.catalog, 0).add("SKU-100", 1);
      return shop.orders.placeGuestOrder(cart, { email: badEmail(param) }, GOOD_CARD);
    },
  },
  {
    id: "customers-update-email",
    bug: "shop.customers.update-email",
    run(param) {
      const shop = createShop(param);
      const customer = newCustomer(shop, param);
      if (route(param) === 0) {
        return shop.customers.updateEmail(customer.id, badEmail(param));
      }
      return shop.customers.importRows([{ id: customer.id, email: badEmail(param) }]);
    },
  },
  {
    id: "util-parse-quantity",
    bug: "shop.util.parse-quantity",
    run(param) {
      const shop = createShop(param);
      const raw = String(100 + param);
      const cart = new Cart(shop.catalog, 1);
      if (route(param) === 0) {
        return cart.add("SKU-100", raw);
      }
      return cart.add("SKU-100", 1).updateQuantity("SKU-100", raw);
    },
  },
  {
    id: "payments-declined",
    bug: "shop.payments.declined",
    run(param) {
      const shop = createShop(param);
      if (route(param) === 0) {
        const customer = newCustomer(shop, param);
        const cart = new Cart(shop.catalog, customer.id).add("SKU-200", 1);
        return shop.orders.place(cart, customer, badCard(param));
      }
      const order = paidOrder(shop, param);
      return shop.orders.retryPayment(order.id, badCard(param));
    },
  },
  {
    id: "payments-refund-exceeds",
    bug: "shop.payments.refund-exceeds",
    run(param) {
      const shop = createShop(param);
      const order = paidOrder(shop, param);
      const amount = order.payment.captured + 100 * param;
      if (route(param) === 0) {
        return shop.orders.refundPartial(order.id, amount);
      }
      return shop.orders.handleDispute(order.id, amount);
    },
  },
  {
    id: "orders-cancel-shipped",
    bug: "shop.orders.cancel-shipped",
    run(param) {
      const shop = createShop(param);
      const order = paidOrder(shop, param);
      shop.orders.ship(order.id, ADDRESS);
      if (route(param) === 0) {
        return shop.orders.cancel(order.id, "changed mind");
      }
      return requestCancellation(shop.orders, order.id, `ticket ${param}`);
    },
  },
  {
    id: "orders-ship-address",
    bug: "shop.orders.ship-address",
    run(param) {
      const shop = createShop(param);
      const order = paidOrder(shop, param);
      if (route(param) === 0) {
        return shop.orders.ship(order.id, { city: "Lima" });
      }
      shop.orders.ship(order.id, ADDRESS);
      return shop.orders.reship(order.id, { postalCode: "" });
    },
  },
  {
    id: "orders-lookup",
    bug: "shop.orders.lookup",
    run(param) {
      const shop = createShop(param);
      const id = 9000 + param;
      if (route(param) === 0) {
        return shop.orders.cancel(id, "duplicate");
      }
      return shop.orders.ship(id, ADDRESS);
    },
  },
  {
    id: "shipping-track",
    bug: "shop.shipping.track",
    run(param) {
      const shop = createShop(param);
      const known = paidOrder(shop, param);
      shop.tracker.record(known.id, "label_created");
      const id = 9000 + param;
      if (route(param) === 0) {
        return shop.tracker.trackShipment(id);
      }
      return shop.tracker.latestFor([known.id, id]);
    },
  },
  {
    id: "util-normalize-url",
    bug: "shop.util.normalize-url",
    run(param) {
      const shop = createShop(param);
      const url = `htp://shop${param}.example/receipt`;
      if (route(param) === 0) {
        const order = paidOrder(shop, param);
        return shop.orders.setReceiptRedirect(order.id, url);
      }
      const customer = newCustomer(shop, param);
      return shop.customers.setCallbackUrl(customer.id, url);
    },
  },
  {
    id: "catalog-price-negative",
    bug: "shop.catalog.price-negative",
    run(param) {
      const shop = createShop(param);
      const discount = 100 + 5 * param;
      if (route(param) === 0) {
        return quote(shop, "SKU-200", 1, discount);
      }
      const cart = new Cart(shop.catalog, 1).add("SKU-200", 1);
      cart.applyCoupon({ code: `MEGA${param}`, percent: discount, expires: "2099-01-01" }, TODAY);
      return cart.total();
    },
  },
  {
    id: "promotions-hot-discount",
    bug: "shop.promotions.hot-discount",
    run(param) {
      const shop = createShop(param);
      const discount = 90 + param;
      if (route(param) === 0) {
        return listing(shop.catalog, discount);
      }
      return flashSale(shop.catalog, "SKU-100", discount);
    },
  },
];

// Distinct bugs that throw the same type with the same message from different sites.
const twins = [
  ["shop.catalog.find-missing", "shop.cart.remove-missing"],
  ["shop.util.require-email", "shop.customers.update-email"],
  ["shop.orders.lookup", "shop.shipping.track"],
];

module.exports = { cases, twins };
