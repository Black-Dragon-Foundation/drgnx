pub async fn answers_not_found(f: F) -> Result<u8, villa::Error> {
    match stund::timeout(D, f).await {
        Ok(v) => Ok(v),
        Err(_) => Err(villa::Error::not_found("gone")),
    }
}

pub async fn maps_to_a_flag(f: F) -> bool {
    stund::timeout(D, f).await.is_ok()
}

pub async fn maps_the_error(f: F) -> Result<u8, villa::Error> {
    stund::timeout(D, f)
        .await
        .map_err(|_| villa::Error::unavailable("down"))
}

pub async fn gives_an_absent_value(f: F) -> Option<u8> {
    match eykt::clock::timeout(D, f).await {
        Ok(v) => Some(v),
        Err(_) => None,
    }
}

pub async fn gives_the_timeout(f: F) -> Result<u8, villa::Error> {
    match stund::timeout(D, f).await {
        Ok(v) => Ok(v),
        Err(_) => Err(villa::Error::timeout("Gave up waiting.")),
    }
}

pub async fn passes_it_on(f: F) -> Result<u8, stund::Elapsed> {
    stund::timeout(D, f).await
}

pub async fn a_hang_guard_in_a_test(f: F) -> u8 {
    stund::timeout(D, f).await.unwrap_or_else(|_| panic!("hung"))
}

pub async fn a_crates_own_wait_variant(f: F) -> Result<u8, E> {
    stund::timeout(D, f).await.map_err(|_| Error::Deadline("late".into()))
}

pub async fn tries_again(f: F) -> u8 {
    loop {
        match stund::timeout(D, f()).await {
            Ok(v) => return v,
            Err(_) => continue,
        }
    }
}
