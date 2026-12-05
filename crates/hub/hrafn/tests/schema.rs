//! The code index's and the vector cache's schema chains: the generated tests (dump, migrated equals fresh, second open).

mod code_index {
    urdr::schema_tests!(hrafn::schema::SCHEMA_CHAIN);
}

mod vector_cache {
    urdr::schema_tests!(hrafn::cache::CACHE_SCHEMA);
}
