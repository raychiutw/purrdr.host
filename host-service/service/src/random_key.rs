use crate::text_format::hex;

pub(crate) fn random_key() -> Option<String> {
    let mut random = [0_u8; 16];
    getrandom::fill(&mut random).ok()?;
    Some(hex(&random))
}
