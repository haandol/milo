/// Makes types that derive serde's traits with `#[serde(remote = "Self")]` readable and writable, each one's reading compiled
/// once, in the crate that calls this macro (see [`jsjson::read_once`]).
#[macro_export]
macro_rules! once {
    ($($name:ident),* $(,)?) => {$(
        impl<'de> $crate::serde::Deserialize<'de> for $name {
            fn deserialize<D: $crate::serde::Deserializer<'de>>(deserializer: D) -> ::std::result::Result<$name, D::Error> {
                #[inline(never)]
                fn read(value: $crate::jsjson::Value) -> ::std::result::Result<$name, $crate::jsjson::Mismatch> {
                    $name::deserialize($crate::jsjson::Reader::new(value))
                }
                $crate::jsjson::read_once(deserializer, read)
            }
        }

        impl $crate::serde::Serialize for $name {
            fn serialize<S: $crate::serde::Serializer>(&self, serializer: S) -> ::std::result::Result<S::Ok, S::Error> {
                $name::serialize(self, serializer)
            }
        }
    )*};
}
