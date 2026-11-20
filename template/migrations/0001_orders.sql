-- kit:example
-- The table repeats the domain invariants as constraints: defence in depth against any
-- writer that bypasses the application.
CREATE TABLE orders (
    seq        BIGINT      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    id         UUID        NOT NULL UNIQUE,
    symbol     TEXT        NOT NULL CHECK (char_length(symbol) BETWEEN 1 AND 16),
    quantity   BIGINT      NOT NULL CHECK (quantity > 0),
    filled     BIGINT      NOT NULL DEFAULT 0 CHECK (filled >= 0 AND filled <= quantity),
    state      SMALLINT    NOT NULL DEFAULT 0 CHECK (state BETWEEN 0 AND 3),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
