package dev.rastro.ledger;

import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.function.Predicate;

/** Spending limits per category. */
final class Budget {
    private final Map<String, Long> limits = new LinkedHashMap<>();

    Budget limit(String category, long cents) {
        limits.put(category, cents);
        return this;
    }

    void check(Map<String, Long> spending) {
        spending.forEach((category, spent) -> {
            Long limit = limits.get(category);
            if (limit != null && spent > limit) {
                throw new BudgetExceededException(category, spent, limit);
            }
        });
    }

    void requireCategories(List<String> categories) {
        Predicate<String> known = limits::containsKey;
        categories.stream().filter(known.negate()).findFirst().ifPresent(category -> {
            throw new IllegalArgumentException("unknown budget category " + category);
        });
    }
}
