package dev.rastro.ledger;

import java.util.HashMap;
import java.util.Map;
import java.util.NoSuchElementException;

/** Converts money with fixed rates in millionths. */
final class CurrencyConverter {
    private final Map<String, Long> ratesPerMillion = new HashMap<>();

    CurrencyConverter() {
        ratesPerMillion.put("USD->EUR", 920_000L);
        ratesPerMillion.put("EUR->USD", 1_087_000L);
    }

    Money convert(Money amount, String target) {
        if (amount.currency.equals(target)) {
            return amount;
        }
        long rate = rate(amount.currency, target);
        return Money.of(target, amount.cents * rate / 1_000_000L);
    }

    private long rate(String from, String to) {
        return ratesPerMillion.computeIfAbsent(from + "->" + to, pair -> {
            throw new NoSuchElementException("no exchange rate for " + pair);
        });
    }
}
