//! Prints the name of every zone of the embedded database, one a line, for `testdata/generate.ts`.

fn main() {
    for name in jiff_tzdb::available() {
        println!("{name}");
    }
}
