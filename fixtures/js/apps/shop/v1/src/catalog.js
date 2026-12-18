"use strict";

const { NotFoundError, StockError } = require("./errors");
const { formatMoney } = require("./util");

class Catalog {
  constructor(products) {
    this.products = new Map(products.map((product) => [product.sku, { ...product }]));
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
    return product.stock;
  }

  describe(sku) {
    const product = this.find(sku);
    return `${product.name} (${formatMoney(product.price)})`;
  }

  all() {
    return [...this.products.values()];
  }
}

function transferStock(catalog, sku, qty, warehouse) {
  const remaining = catalog.reserve(sku, qty);
  return { sku, qty, warehouse, remaining };
}

module.exports = { Catalog, transferStock };
