"use strict";

const { PaymentError } = require("./errors");
const { formatMoney } = require("./util");

function makeGateway(config) {
  let attempts = 0;
  const isDeclined = (card) => config.declinedPrefixes.some((prefix) => card.last4.startsWith(prefix));

  const authorize = (orderId, card, amount) => {
    attempts += 1;
    if (isDeclined(card)) {
      throw new PaymentError(`card ending ${card.last4} declined for order ${orderId}`);
    }
    return { orderId, amount, authorization: `${config.prefix}-${orderId}-${attempts}` };
  };

  const capture = (auth) => ({ ...auth, captured: auth.amount });

  return { authorize, capture, attempts: () => attempts };
}

function refund(payment, amount) {
  if (amount > payment.captured) {
    throw new PaymentError(`refund of ${formatMoney(amount)} exceeds captured ${formatMoney(payment.captured)} on order ${payment.orderId}`);
  }
  payment.captured -= amount;
  return { orderId: payment.orderId, refunded: amount };
}

module.exports = { makeGateway, refund };
