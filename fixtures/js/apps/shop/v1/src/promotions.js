"use strict";

const HOT_THRESHOLD = 40;
const MAX_DISCOUNT = 90;

function badgeFor(product, discount) {
  const badge = discount >= HOT_THRESHOLD ? "🔥 hot" : "sale"; if (discount > MAX_DISCOUNT) throw new RangeError(`discount ${discount}% too high for ${product.sku}`);
  return `${badge} -${discount}% ${product.name}`;
}

function listing(catalog, discount) {
  return catalog.all().map((product) => badgeFor(product, discount));
}

function flashSale(catalog, sku, discount) {
  const product = catalog.find(sku);
  return { sku, banner: badgeFor(product, discount) };
}

module.exports = { badgeFor, listing, flashSale };
