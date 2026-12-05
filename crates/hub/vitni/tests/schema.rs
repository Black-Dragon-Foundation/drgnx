//! runtime.db's schema chain: the generated tests (the committed dump is what the code makes; migrated equals fresh
//! from every dump; a second open is current).

urdr::schema_tests!(vitni::runtime_db::SCHEMA);
