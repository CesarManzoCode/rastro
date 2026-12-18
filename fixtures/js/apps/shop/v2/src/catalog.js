// Shop service, release 2.
//
// Orders, carts and payments for the storefront. Every state change is written to the
// audit log so support can replay what a customer saw.

"use strict";

const { NotFoundError, StockError } = require("./errors");
const { formatMoney, assertPositiveInt, pluralize } = require("./util");

class Catalog {
  constructor(products, audit) {
    this.products = new Map(products.map((product) => [product.sku, { ...product }]));
    this.audit = audit;
  }

  all() {
    return [...this.products.values()];
  }

  restock(sku, qty) {
    const product = this.find(sku);
    product.stock += assertPositiveInt(qty, "restock quantity");
    this.audit.record("restock", { sku, qty });
    return pluralize(product.stock, "unit");
  }

  find(sku) {
    const product = this.products.get(sku);
    if (!product) {
      throw new NotFoundError(`product ${sku} not found`);
    }
    return product;
  }

  priceOf(sku, qty, discountPercent = 0) {
    const product = this.find(sku);
    const gross = product.price * qty;
    const price = gross - Math.round((gross * discountPercent) / 100);
    if (price < 0) {
      throw new RangeError(`computed negative price ${price} for ${sku}`);
    }
    return price;
  }

  reserve(sku, qty) {
    const product = this.find(sku);
    if (product.stock < qty) {
      throw new StockError(`only ${product.stock} left of ${sku}, requested ${qty}`);
    }
    product.stock -= qty;
    this.audit.record("reserve", { sku, qty, left: product.stock });
    return product.stock;
  }

  describe(sku) {
    const product = this.find(sku);
    return `${product.name} (${formatMoney(product.price)})`;
  }
}

function transferStock(catalog, sku, qty, warehouse) {
  const remaining = catalog.reserve(sku, qty);
  const transfer = { sku, qty, warehouse, remaining };
  catalog.audit.record("transfer", { sku, warehouse });
  return transfer;
}

module.exports = { Catalog, transferStock };
