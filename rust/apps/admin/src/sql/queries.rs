//! 管理画面の SQL エディタが流す決まった問い合わせ。Python の `webapp_admin/api/sql.py` の三重引用の文字を、
//! 空白と改行まで同じに写したもの（`pg_stat_activity` に出る文と、エラーの位置が同じになるように）。
//! `sql.py` にそのまま入っていることは、[`super`] のテストが確かめる。

/// `list_servers` の版（`SHOW server_version`）。
pub const VERSION_SQL: &str = "SHOW server_version";

/// `cancel_query` の止め方。
pub const CANCEL_SQL: &str = "SELECT pg_cancel_backend($1)";

/// データベースの一覧（`list_servers`）。
pub const DATABASES_SQL: &str = r#"
                SELECT d.datname AS name,
                       pg_catalog.pg_database_size(d.datname) AS bytes,
                       pg_catalog.pg_get_userbyid(d.datdba) AS owner
                  FROM pg_catalog.pg_database d
                 WHERE NOT d.datistemplate AND d.datallowconn
                 ORDER BY d.datname
                "#;

/// 表と見せ物の一覧（`list_objects`）。
pub const TABLES_SQL: &str = r#"
            -- relkind は "char"（内部用の1バイト型）で、asyncpg は str ではなく
            -- bytes で返す。素通しすると JSONResponse の json.dumps で
            -- "Object of type bytes is not JSON serializable" になるため text へ。
            SELECT n.nspname AS schema, c.relname AS name, c.relkind::text AS kind,
                   c.reltuples::bigint AS approx_rows,
                   pg_catalog.pg_total_relation_size(c.oid) AS bytes,
                   obj_description(c.oid, 'pg_class') AS comment
              FROM pg_catalog.pg_class c
              JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
             WHERE c.relkind = ANY('{r,p,v,m,f}')
               AND n.nspname <> ALL($1::text[])
             ORDER BY n.nspname, c.relname
             LIMIT 3000
            "#;

/// 列の一覧（`list_objects`）。
pub const COLUMNS_SQL: &str = r#"
            SELECT n.nspname AS schema, c.relname AS table, a.attname AS name,
                   pg_catalog.format_type(a.atttypid, a.atttypmod) AS type,
                   a.attnotnull AS not_null,
                   COALESCE(bool_or(i.indisprimary), false) AS is_pk,
                   pg_catalog.pg_get_expr(d.adbin, d.adrelid) AS default_value
              FROM pg_catalog.pg_attribute a
              JOIN pg_catalog.pg_class c ON c.oid = a.attrelid
              JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
              LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = c.oid AND d.adnum = a.attnum
              LEFT JOIN pg_catalog.pg_index i
                     ON i.indrelid = c.oid AND i.indisprimary AND a.attnum = ANY(i.indkey)
             WHERE a.attnum > 0 AND NOT a.attisdropped
               AND c.relkind = ANY('{r,p,v,m,f}')
               AND n.nspname <> ALL($1::text[])
             GROUP BY n.nspname, c.relname, a.attname, a.attnum, a.atttypid, a.atttypmod,
                      a.attnotnull, d.adbin, d.adrelid
             ORDER BY n.nspname, c.relname, a.attnum
             LIMIT 20000
            "#;

/// 1 つの表の列（`table_ddl`）。
pub const DDL_COLUMNS_SQL: &str = r#"
            SELECT a.attname AS name,
                   pg_catalog.format_type(a.atttypid, a.atttypmod) AS type,
                   a.attnotnull AS not_null,
                   pg_catalog.pg_get_expr(d.adbin, d.adrelid) AS default_value
              FROM pg_catalog.pg_attribute a
              JOIN pg_catalog.pg_class c ON c.oid = a.attrelid
              JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
              LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = c.oid AND d.adnum = a.attnum
             WHERE n.nspname = $1 AND c.relname = $2 AND a.attnum > 0 AND NOT a.attisdropped
             ORDER BY a.attnum
            "#;

/// 1 つの表の制約（`table_ddl`）。
pub const CONSTRAINTS_SQL: &str = r#"
            SELECT con.conname AS name, pg_catalog.pg_get_constraintdef(con.oid) AS definition
              FROM pg_catalog.pg_constraint con
              JOIN pg_catalog.pg_class c ON c.oid = con.conrelid
              JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = $1 AND c.relname = $2
             ORDER BY con.contype, con.conname
            "#;

/// 1 つの表の索引（`table_ddl`）。
pub const INDEXES_SQL: &str = r#"
            SELECT indexname AS name, indexdef AS definition
              FROM pg_catalog.pg_indexes
             WHERE schemaname = $1 AND tablename = $2
             ORDER BY indexname
            "#;
