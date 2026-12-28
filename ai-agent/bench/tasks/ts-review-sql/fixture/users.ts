type Db = { query(sql: string): Promise<unknown[]> };

/** Finds users whose name starts with `prefix` (typed by the visitor). */
export async function searchUsers(db: Db, prefix: string, limit = 20) {
  const sql = "SELECT id, name FROM users WHERE name LIKE '" + prefix + "%' LIMIT " + limit;
  return db.query(sql);
}
