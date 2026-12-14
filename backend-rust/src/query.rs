use percent_encoding::percent_decode_str;

pub(crate) fn bind_string(query: Option<&str>, name: &str) -> Option<String> {
    for pair in query.unwrap_or("").split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if form_decode(key).eq_ignore_ascii_case(name) {
            let value = form_decode(value);
            return (!value.trim().is_empty()).then_some(value);
        }
    }
    None
}

fn form_decode(value: &str) -> String {
    percent_decode_str(&value.replace('+', " "))
        .decode_utf8_lossy()
        .into_owned()
}
