-- Seeds the SQL Server test server. Run as sa by `scripts/test-dbs.sh up` once the server
-- is healthy (sqlcmd -b -i); idempotent, so every `up` runs it again.
-- tablemax_test: schema `fixture` with the tables `customers` and `orders` (primary keys,
--   one foreign key), the view `paid_orders`, the procedure `p_orders` and the function
--   `f_total`.
-- tablemax_other: an empty database that `reader` cannot open.
-- Login `reader` / `Tablemax-test-1` (fake, documented): db_datareader on tablemax_test only.
SET NOCOUNT ON;
GO
IF DB_ID(N'tablemax_test') IS NULL CREATE DATABASE tablemax_test;
GO
IF DB_ID(N'tablemax_other') IS NULL CREATE DATABASE tablemax_other;
GO
IF SUSER_ID(N'reader') IS NULL CREATE LOGIN reader WITH PASSWORD = N'Tablemax-test-1';
GO
USE tablemax_test;
GO
IF SCHEMA_ID(N'fixture') IS NULL EXEC (N'CREATE SCHEMA fixture AUTHORIZATION dbo');
GO
IF OBJECT_ID(N'fixture.customers', N'U') IS NULL
  CREATE TABLE fixture.customers (
    id int NOT NULL CONSTRAINT pk_customers PRIMARY KEY,
    name nvarchar(100) NOT NULL,
    city nvarchar(100) NULL
  );
GO
IF OBJECT_ID(N'fixture.orders', N'U') IS NULL
  CREATE TABLE fixture.orders (
    id int NOT NULL CONSTRAINT pk_orders PRIMARY KEY,
    customer_id int NOT NULL
      CONSTRAINT fk_orders_customer REFERENCES fixture.customers (id),
    status nvarchar(20) NOT NULL,
    total decimal(10, 2) NOT NULL
  );
GO
IF NOT EXISTS (SELECT 1 FROM fixture.customers)
  INSERT INTO fixture.customers (id, name, city) VALUES
    (1, N'Ada', N'London'),
    (2, N'Linus', N'Helsinki'),
    (3, N'Grace', N'New York');
GO
IF NOT EXISTS (SELECT 1 FROM fixture.orders)
  INSERT INTO fixture.orders (id, customer_id, status, total) VALUES
    (1, 1, N'paid', 120.50),
    (2, 2, N'open', 40.00),
    (3, 1, N'paid', 15.25),
    (4, 3, N'cancelled', 99.00);
GO
CREATE OR ALTER VIEW fixture.paid_orders AS
  SELECT id, customer_id, total FROM fixture.orders WHERE status = N'paid';
GO
CREATE OR ALTER PROCEDURE fixture.p_orders @status nvarchar(20) AS
BEGIN
  SET NOCOUNT ON;
  SELECT id, customer_id, status, total FROM fixture.orders
  WHERE status = @status ORDER BY id;
END;
GO
CREATE OR ALTER FUNCTION fixture.f_total (@customer_id int) RETURNS decimal(10, 2) AS
BEGIN
  RETURN (SELECT COALESCE(SUM(total), 0) FROM fixture.orders WHERE customer_id = @customer_id);
END;
GO
IF DATABASE_PRINCIPAL_ID(N'reader') IS NULL CREATE USER reader FOR LOGIN reader;
GO
ALTER ROLE db_datareader ADD MEMBER reader;
GO
