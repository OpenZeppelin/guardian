pub mod account_schemes;
pub mod execution;
pub mod stage;

/// Reads an optional positive-integer environment variable, rejecting zero
/// and malformed values with the variable name in the error.
pub(crate) fn positive_u32_from_env(key: &str, default: u32) -> Result<u32, String> {
    match std::env::var(key) {
        Ok(raw) => match raw.trim().parse::<u32>() {
            Ok(0) => Err(format!("{key} must be a positive integer, got 0")),
            Ok(value) => Ok(value),
            Err(_) => Err(format!("{key} must be a positive integer, got {raw:?}")),
        },
        Err(std::env::VarError::NotPresent) => Ok(default),
        Err(std::env::VarError::NotUnicode(_)) => Err(format!("{key} must contain valid UTF-8")),
    }
}

/// Reads an optional listening port from the environment, rejecting zero and
/// malformed values with the variable name in the error.
pub fn port_from_env(key: &str, default: u16) -> Result<u16, String> {
    match std::env::var(key) {
        Ok(raw) => match raw.trim().parse::<u16>() {
            Ok(0) => Err(format!("{key} must be a port from 1 to 65535, got 0")),
            Ok(port) => Ok(port),
            Err(_) => Err(format!("{key} must be a port from 1 to 65535, got {raw:?}")),
        },
        Err(std::env::VarError::NotPresent) => Ok(default),
        Err(std::env::VarError::NotUnicode(_)) => Err(format!("{key} must contain valid UTF-8")),
    }
}

#[cfg(test)]
mod tests {
    use super::port_from_env;

    fn port_with(key: &str, value: Option<&str>) -> Result<u16, String> {
        let _lock = crate::testing::env_lock::ENV_LOCK.lock().unwrap();
        // SAFETY: serialized by ENV_LOCK.
        unsafe {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        port_from_env(key, 3000)
    }

    #[test]
    fn an_unset_port_is_the_default() {
        assert_eq!(port_with("GUARDIAN_TEST_PORT_UNSET", None), Ok(3000));
    }

    #[test]
    fn a_set_port_is_read() {
        assert_eq!(
            port_with("GUARDIAN_TEST_PORT_SET", Some(" 18080 ")),
            Ok(18080)
        );
    }

    #[test]
    fn zero_out_of_range_and_malformed_ports_are_refused() {
        for (key, value) in [
            ("GUARDIAN_TEST_PORT_ZERO", "0"),
            ("GUARDIAN_TEST_PORT_RANGE", "65536"),
            ("GUARDIAN_TEST_PORT_TEXT", "http"),
        ] {
            let error = port_with(key, Some(value)).unwrap_err();
            assert!(error.contains(key), "{error}");
        }
    }
}
