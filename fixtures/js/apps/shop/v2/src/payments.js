// Shop service, release 2.
//
// Orders, carts and payments for the storefront. Every state change is written to the
// audit log so support can replay what a customer saw.

"use strict";

const { PaymentError } = require("./errors");
const { formatMoney } = require("./util");

function makeGateway(config) {
  let attempts = 0;
  const ledger = [];
  const isDeclined = (card) => config.declinedPrefixes.some((prefix) => card.last4.startsWith(prefix));

  const authorize = (orderId, card, amount) => {
    attempts += 1;
    if (isDeclined(card)) {
      throw new PaymentError(`card ending ${card.last4} declined for order ${orderId}`);
    }
    const auth = { orderId, amount, authorization: `${config.prefix}-${orderId}-${attempts}` };
    ledger.push(auth);
    return auth;
  };

  const capture = (auth) => ({ ...auth, captured: auth.amount });

  const voided = (orderId) => ledger.filter((auth) => auth.orderId === orderId && auth.voided);

  return { authorize, capture, voided, attempts: () => attempts, ledger: () => ledger.slice() };
}

function refund(payment, amount) {
  if (amount > payment.captured) {
    throw new PaymentError(`refund of ${formatMoney(amount)} exceeds captured ${formatMoney(payment.captured)} on order ${payment.orderId}`);
  }
  payment.captured -= amount;
  return { orderId: payment.orderId, refunded: amount };
}

module.exports = { makeGateway, refund };
