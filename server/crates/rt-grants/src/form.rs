//! The form that a browser would post to an S3 bucket.

use std::fmt::Write;

use bytes::Bytes;
use cruntime::Record;

/// A form as it is sent.
pub(crate) struct Form {
    pub(crate) content_type: String,
    pub(crate) body: Bytes,
}

/// The form of a POST policy: the grant's fields in their order, then the output as the file `output.json`, which S3
/// requires last.
pub(crate) fn upload_form(fields: &Record<String>, output: &[u8]) -> base::Result<Form> {
    let mut random = [0; 30];
    getrandom::fill(&mut random).map_err(base::Error::new)?;
    let boundary = hex::encode(random);
    let mut head = String::new();
    for (name, value) in fields.iter() {
        // Writing to a string does not fail.
        let _ = write!(
            head,
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"\r\n\r\n{value}\r\n",
            quoted(name)
        );
    }
    let _ = write!(
        head,
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"output.json\"\r\n\
         Content-Type: application/json\r\n\r\n"
    );
    let body = [head.as_bytes(), output, format!("\r\n--{boundary}--\r\n").as_bytes()].concat();
    Ok(Form { content_type: format!("multipart/form-data; boundary={boundary}"), body: body.into() })
}

/// A field's name within quotes.
fn quoted(name: &str) -> String {
    name.replace('\\', "\\\\").replace('"', "\\\"").replace('\r', "%0D").replace('\n', "%0A")
}
