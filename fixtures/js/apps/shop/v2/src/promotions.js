// Shop service, release 2.
//
// Orders, carts and payments for the storefront. Every state change is written to the
// audit log so support can replay what a customer saw.

"use strict";

const HOT_THRESHOLD = 40;
const MAX_DISCOUNT = 90;
const SEASONS = { winter: 1.1, summer: 1.0 };

function seasonalDiscount(discount, season) {
  return Math.round(discount * (SEASONS[season] || 1));
}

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

module.exports = { badgeFor, listing, flashSale, seasonalDiscount };
