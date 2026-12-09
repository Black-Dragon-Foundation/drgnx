//! runtime.db's and jobs.db's schema chains: the generated tests (the committed dump is what the code makes; migrated
//! equals fresh from every dump; a second open is current).

mod runtime {
    urdr::schema_tests!(vitni::runtime_db::SCHEMA);
}

mod jobs {
    urdr::schema_tests!(vitni::jobs_db::SCHEMA);
}

mod decisions {
    urdr::schema_tests!(vitni::decisions_db::SCHEMA);
}
