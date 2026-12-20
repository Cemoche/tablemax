-- Demo "shop" dataset for SQL Server 2022. Run as sa by scripts/demo-db.sh (sqlcmd -b),
-- which drops and recreates the database `shop` first. Needs no other database.
SET NOCOUNT ON;
GO
CREATE TABLE dbo.customers (
  id         int IDENTITY(1, 1) NOT NULL CONSTRAINT pk_customers PRIMARY KEY,
  email      nvarchar(255) NOT NULL CONSTRAINT uq_customers_email UNIQUE,
  full_name  nvarchar(255) NOT NULL,
  country    nchar(2) NULL,
  is_vip     bit NOT NULL CONSTRAINT df_customers_vip DEFAULT 0,
  balance    decimal(12, 2) NOT NULL CONSTRAINT df_customers_balance DEFAULT 0,
  notes      nvarchar(max) NULL,
  created_at datetime2(3) NOT NULL,
  row_ver    rowversion NOT NULL
);
GO
CREATE TABLE dbo.orders (
  id          int IDENTITY(1, 1) NOT NULL CONSTRAINT pk_orders PRIMARY KEY,
  customer_id int NOT NULL,
  status      nvarchar(20) NOT NULL,
  total       decimal(12, 2) NOT NULL CONSTRAINT df_orders_total DEFAULT 0,
  placed_at   datetime2(3) NOT NULL,
  shipped_at  datetime2(3) NULL,
  CONSTRAINT fk_orders_customer FOREIGN KEY (customer_id) REFERENCES dbo.customers (id),
  CONSTRAINT ck_orders_status CHECK (status IN (N'pending', N'paid', N'shipped', N'delivered', N'cancelled'))
);
GO
CREATE INDEX orders_customer_idx ON dbo.orders (customer_id);
GO
-- 500 customers and 2000 orders from a number list: the same rows on every run.
WITH n AS (
  SELECT TOP (500) ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) AS i
  FROM sys.all_objects AS a CROSS JOIN sys.all_objects AS b
)
INSERT INTO dbo.customers (email, full_name, country, is_vip, balance, notes, created_at)
SELECT CONCAT(N'customer', i, N'@example.com'),
       CONCAT(N'Customer ', i),
       CASE i % 5 WHEN 0 THEN N'FR' WHEN 1 THEN N'DE' WHEN 2 THEN N'US' WHEN 3 THEN N'JP' ELSE NULL END,
       CASE WHEN i % 17 = 0 THEN 1 ELSE 0 END,
       CAST((i * 37) % 10000 AS decimal(12, 2)) / 100,
       CASE WHEN i % 11 = 0 THEN N'Notes with [brackets], 100% and under_score' ELSE NULL END,
       DATEADD(minute, i * 997, CAST('2025-01-01T00:00:00' AS datetime2(3)))
FROM n;
GO
WITH n AS (
  SELECT TOP (2000) ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) AS i
  FROM sys.all_objects AS a CROSS JOIN sys.all_objects AS b
)
INSERT INTO dbo.orders (customer_id, status, total, placed_at, shipped_at)
SELECT 1 + (i * 7) % 500,
       CASE i % 5 WHEN 0 THEN N'pending' WHEN 1 THEN N'paid' WHEN 2 THEN N'shipped' WHEN 3 THEN N'delivered' ELSE N'cancelled' END,
       CAST((i * 131) % 50000 AS decimal(12, 2)) / 100,
       DATEADD(minute, i * 311, CAST('2025-03-01T00:00:00' AS datetime2(3))),
       CASE WHEN i % 5 IN (2, 3) THEN DATEADD(day, 2, DATEADD(minute, i * 311, CAST('2025-03-01T00:00:00' AS datetime2(3)))) ELSE NULL END
FROM n;
GO
CREATE VIEW dbo.paid_orders AS
  SELECT o.id, o.customer_id, c.full_name, o.total, o.placed_at
  FROM dbo.orders AS o JOIN dbo.customers AS c ON c.id = o.customer_id
  WHERE o.status = N'paid';
GO
CREATE PROCEDURE dbo.orders_of @customer_id int AS
BEGIN
  SET NOCOUNT ON;
  SELECT id, status, total, placed_at FROM dbo.orders WHERE customer_id = @customer_id ORDER BY id;
  SELECT COUNT_BIG(*) AS order_count, SUM(total) AS order_total FROM dbo.orders WHERE customer_id = @customer_id;
END;
GO
