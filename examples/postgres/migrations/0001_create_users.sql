CREATE TABLE users (
    id    BIGSERIAL PRIMARY KEY,
    email TEXT NOT NULL CHECK (length(email) BETWEEN 3 AND 254),
    name  TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 100)
);

-- Case-insensitive uniqueness; the constraint name is mapped to the `email` field in the API.
CREATE UNIQUE INDEX users_email_key ON users (lower(email));
