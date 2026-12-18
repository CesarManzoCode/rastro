// Shop service, release 2.
//
// Orders, carts and payments for the storefront. Every state change is written to the
// audit log so support can replay what a customer saw.

"use strict";

class AppError extends Error {
  constructor(message, code) {
    super(message);
    this.name = "AppError";
    this.code = code;
  }
}

class NotFoundError extends AppError {
  constructor(message) {
    super(message, "not_found");
    this.name = "NotFoundError";
  }
}

class ValidationError extends AppError {
  constructor(message) {
    super(message, "invalid");
    this.name = "ValidationError";
  }
}

class PaymentError extends AppError {
  constructor(message) {
    super(message, "payment");
    this.name = "PaymentError";
  }
}

class StockError extends AppError {
  constructor(message) {
    super(message, "stock");
    this.name = "StockError";
  }
}

module.exports = { AppError, NotFoundError, ValidationError, PaymentError, StockError };
