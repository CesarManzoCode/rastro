package dev.rastro.ledger;

/** Spending in a category went over its limit. */
final class BudgetExceededException extends LedgerException {
    BudgetExceededException(String category, long spent, long limit) {
        super("budget '" + category + "' exceeded: " + spent + " > " + limit);
    }
}
