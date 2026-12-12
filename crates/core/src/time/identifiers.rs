//! The canonical time zone names and the offsets of time zone abbreviations, as PHP's `DateTimeZone` knows them.
//!
//! The names are the IANA time zone database's `zone.tab` (release 2026f) and `UTC`, which is what PHP's
//! `DateTimeZone::listIdentifiers()` returns. The abbreviations are the ones PHP's `DateTimeZone::listAbbreviations()`
//! lists, each with the offset `new DateTimeZone($abbreviation)` has.

use jiff::tz::Offset;

/// The canonical name of every time zone, in order, with `UTC` last: the names PHP's
/// `DateTimeZone::listIdentifiers()` returns.
///
/// The time zone database also knows older names, such as `Asia/Calcutta` for `Asia/Kolkata`, and
/// [`time_zone`](super::time_zone) reads them. This list leaves them out, so use it to offer
/// people a time zone to choose.
///
/// ```
/// use laravel::time::time_zone_identifiers;
///
/// let names = time_zone_identifiers();
///
/// assert!(names.contains(&"Asia/Kolkata"));
/// assert!(!names.contains(&"Asia/Calcutta"));
/// assert_eq!(names.last(), Some(&"UTC"));
/// ```
#[must_use]
pub const fn time_zone_identifiers() -> &'static [&'static str] {
    &IDENTIFIERS
}

/// The offset from UTC of a time zone abbreviation, such as `EST`, `CEST`, or `Z`, in any letter
/// case, as PHP's `new DateTimeZone("EST")` reads it. Returns `None` for text PHP doesn't know as
/// an abbreviation.
///
/// An abbreviation isn't a time zone: it names one offset, so `EST` is always five hours behind
/// UTC and `EDT` four. Where several places share an abbreviation, PHP's choice applies, which
/// may be a historical one: `KST` is `+08:30`, the offset Korea used until 1961, and `IST` is
/// Israel's. Prefer a name such as `Asia/Seoul`, and use this function to read stored values or
/// input that PHP accepted.
///
/// ```
/// use laravel::time::time_zone_abbreviation;
/// use laravel::time::tz::TimeZone;
///
/// let eastern = time_zone_abbreviation("est").map(TimeZone::fixed);
///
/// assert_eq!(time_zone_abbreviation("EST").map(|offset| offset.seconds()), Some(-18_000));
/// assert_eq!(time_zone_abbreviation("Z").map(|offset| offset.seconds()), Some(0));
/// assert!(time_zone_abbreviation("Asia/Seoul").is_none());
/// assert!(eastern.is_some());
/// ```
#[must_use]
pub fn time_zone_abbreviation(abbreviation: &str) -> Option<Offset> {
    if abbreviation.len() > LONGEST_ABBREVIATION || !abbreviation.is_ascii() {
        return None;
    }
    let lowercase = abbreviation.to_ascii_lowercase();
    let index = ABBREVIATIONS
        .binary_search_by(|(known, _)| (*known).cmp(lowercase.as_str()))
        .ok()?;

    Offset::from_seconds(ABBREVIATIONS[index].1).ok()
}

const LONGEST_ABBREVIATION: usize = 4;

#[rustfmt::skip]
const IDENTIFIERS: [&str; 419] = [
    "Africa/Abidjan", "Africa/Accra", "Africa/Addis_Ababa", "Africa/Algiers",
    "Africa/Asmara", "Africa/Bamako", "Africa/Bangui", "Africa/Banjul",
    "Africa/Bissau", "Africa/Blantyre", "Africa/Brazzaville", "Africa/Bujumbura",
    "Africa/Cairo", "Africa/Casablanca", "Africa/Ceuta", "Africa/Conakry",
    "Africa/Dakar", "Africa/Dar_es_Salaam", "Africa/Djibouti", "Africa/Douala",
    "Africa/El_Aaiun", "Africa/Freetown", "Africa/Gaborone", "Africa/Harare",
    "Africa/Johannesburg", "Africa/Juba", "Africa/Kampala", "Africa/Khartoum",
    "Africa/Kigali", "Africa/Kinshasa", "Africa/Lagos", "Africa/Libreville",
    "Africa/Lome", "Africa/Luanda", "Africa/Lubumbashi", "Africa/Lusaka",
    "Africa/Malabo", "Africa/Maputo", "Africa/Maseru", "Africa/Mbabane",
    "Africa/Mogadishu", "Africa/Monrovia", "Africa/Nairobi", "Africa/Ndjamena",
    "Africa/Niamey", "Africa/Nouakchott", "Africa/Ouagadougou", "Africa/Porto-Novo",
    "Africa/Sao_Tome", "Africa/Tripoli", "Africa/Tunis", "Africa/Windhoek",
    "America/Adak", "America/Anchorage", "America/Anguilla", "America/Antigua",
    "America/Araguaina", "America/Argentina/Buenos_Aires", "America/Argentina/Catamarca", "America/Argentina/Cordoba",
    "America/Argentina/Jujuy", "America/Argentina/La_Rioja", "America/Argentina/Mendoza", "America/Argentina/Rio_Gallegos",
    "America/Argentina/Salta", "America/Argentina/San_Juan", "America/Argentina/San_Luis", "America/Argentina/Tucuman",
    "America/Argentina/Ushuaia", "America/Aruba", "America/Asuncion", "America/Atikokan",
    "America/Bahia", "America/Bahia_Banderas", "America/Barbados", "America/Belem",
    "America/Belize", "America/Blanc-Sablon", "America/Boa_Vista", "America/Bogota",
    "America/Boise", "America/Cambridge_Bay", "America/Campo_Grande", "America/Cancun",
    "America/Caracas", "America/Cayenne", "America/Cayman", "America/Chicago",
    "America/Chihuahua", "America/Ciudad_Juarez", "America/Costa_Rica", "America/Coyhaique",
    "America/Creston", "America/Cuiaba", "America/Curacao", "America/Danmarkshavn",
    "America/Dawson", "America/Dawson_Creek", "America/Denver", "America/Detroit",
    "America/Dominica", "America/Edmonton", "America/Eirunepe", "America/El_Salvador",
    "America/Fort_Nelson", "America/Fortaleza", "America/Glace_Bay", "America/Goose_Bay",
    "America/Grand_Turk", "America/Grenada", "America/Guadeloupe", "America/Guatemala",
    "America/Guayaquil", "America/Guyana", "America/Halifax", "America/Havana",
    "America/Hermosillo", "America/Indiana/Indianapolis", "America/Indiana/Knox", "America/Indiana/Marengo",
    "America/Indiana/Petersburg", "America/Indiana/Tell_City", "America/Indiana/Vevay", "America/Indiana/Vincennes",
    "America/Indiana/Winamac", "America/Inuvik", "America/Iqaluit", "America/Jamaica",
    "America/Juneau", "America/Kentucky/Louisville", "America/Kentucky/Monticello", "America/Kralendijk",
    "America/La_Paz", "America/Lima", "America/Los_Angeles", "America/Lower_Princes",
    "America/Maceio", "America/Managua", "America/Manaus", "America/Marigot",
    "America/Martinique", "America/Matamoros", "America/Mazatlan", "America/Menominee",
    "America/Merida", "America/Metlakatla", "America/Mexico_City", "America/Miquelon",
    "America/Moncton", "America/Monterrey", "America/Montevideo", "America/Montserrat",
    "America/Nassau", "America/New_York", "America/Nome", "America/Noronha",
    "America/North_Dakota/Beulah", "America/North_Dakota/Center", "America/North_Dakota/New_Salem", "America/Nuuk",
    "America/Ojinaga", "America/Panama", "America/Paramaribo", "America/Phoenix",
    "America/Port-au-Prince", "America/Port_of_Spain", "America/Porto_Velho", "America/Puerto_Rico",
    "America/Punta_Arenas", "America/Rankin_Inlet", "America/Recife", "America/Regina",
    "America/Resolute", "America/Rio_Branco", "America/Santarem", "America/Santiago",
    "America/Santo_Domingo", "America/Sao_Paulo", "America/Scoresbysund", "America/Sitka",
    "America/St_Barthelemy", "America/St_Johns", "America/St_Kitts", "America/St_Lucia",
    "America/St_Thomas", "America/St_Vincent", "America/Swift_Current", "America/Tegucigalpa",
    "America/Thule", "America/Tijuana", "America/Toronto", "America/Tortola",
    "America/Vancouver", "America/Whitehorse", "America/Winnipeg", "America/Yakutat",
    "Antarctica/Casey", "Antarctica/Davis", "Antarctica/DumontDUrville", "Antarctica/Macquarie",
    "Antarctica/Mawson", "Antarctica/McMurdo", "Antarctica/Palmer", "Antarctica/Rothera",
    "Antarctica/Syowa", "Antarctica/Troll", "Antarctica/Vostok", "Arctic/Longyearbyen",
    "Asia/Aden", "Asia/Almaty", "Asia/Amman", "Asia/Anadyr",
    "Asia/Aqtau", "Asia/Aqtobe", "Asia/Ashgabat", "Asia/Atyrau",
    "Asia/Baghdad", "Asia/Bahrain", "Asia/Baku", "Asia/Bangkok",
    "Asia/Barnaul", "Asia/Beirut", "Asia/Bishkek", "Asia/Brunei",
    "Asia/Chita", "Asia/Colombo", "Asia/Damascus", "Asia/Dhaka",
    "Asia/Dili", "Asia/Dubai", "Asia/Dushanbe", "Asia/Famagusta",
    "Asia/Gaza", "Asia/Hebron", "Asia/Ho_Chi_Minh", "Asia/Hong_Kong",
    "Asia/Hovd", "Asia/Irkutsk", "Asia/Jakarta", "Asia/Jayapura",
    "Asia/Jerusalem", "Asia/Kabul", "Asia/Kamchatka", "Asia/Karachi",
    "Asia/Kathmandu", "Asia/Khandyga", "Asia/Kolkata", "Asia/Krasnoyarsk",
    "Asia/Kuala_Lumpur", "Asia/Kuching", "Asia/Kuwait", "Asia/Macau",
    "Asia/Magadan", "Asia/Makassar", "Asia/Manila", "Asia/Muscat",
    "Asia/Nicosia", "Asia/Novokuznetsk", "Asia/Novosibirsk", "Asia/Omsk",
    "Asia/Oral", "Asia/Phnom_Penh", "Asia/Pontianak", "Asia/Pyongyang",
    "Asia/Qatar", "Asia/Qostanay", "Asia/Qyzylorda", "Asia/Riyadh",
    "Asia/Sakhalin", "Asia/Samarkand", "Asia/Seoul", "Asia/Shanghai",
    "Asia/Singapore", "Asia/Srednekolymsk", "Asia/Taipei", "Asia/Tashkent",
    "Asia/Tbilisi", "Asia/Tehran", "Asia/Thimphu", "Asia/Tokyo",
    "Asia/Tomsk", "Asia/Ulaanbaatar", "Asia/Urumqi", "Asia/Ust-Nera",
    "Asia/Vientiane", "Asia/Vladivostok", "Asia/Yakutsk", "Asia/Yangon",
    "Asia/Yekaterinburg", "Asia/Yerevan", "Atlantic/Azores", "Atlantic/Bermuda",
    "Atlantic/Canary", "Atlantic/Cape_Verde", "Atlantic/Faroe", "Atlantic/Madeira",
    "Atlantic/Reykjavik", "Atlantic/South_Georgia", "Atlantic/St_Helena", "Atlantic/Stanley",
    "Australia/Adelaide", "Australia/Brisbane", "Australia/Broken_Hill", "Australia/Darwin",
    "Australia/Eucla", "Australia/Hobart", "Australia/Lindeman", "Australia/Lord_Howe",
    "Australia/Melbourne", "Australia/Perth", "Australia/Sydney", "Europe/Amsterdam",
    "Europe/Andorra", "Europe/Astrakhan", "Europe/Athens", "Europe/Belgrade",
    "Europe/Berlin", "Europe/Bratislava", "Europe/Brussels", "Europe/Bucharest",
    "Europe/Budapest", "Europe/Busingen", "Europe/Chisinau", "Europe/Copenhagen",
    "Europe/Dublin", "Europe/Gibraltar", "Europe/Guernsey", "Europe/Helsinki",
    "Europe/Isle_of_Man", "Europe/Istanbul", "Europe/Jersey", "Europe/Kaliningrad",
    "Europe/Kirov", "Europe/Kyiv", "Europe/Lisbon", "Europe/Ljubljana",
    "Europe/London", "Europe/Luxembourg", "Europe/Madrid", "Europe/Malta",
    "Europe/Mariehamn", "Europe/Minsk", "Europe/Monaco", "Europe/Moscow",
    "Europe/Oslo", "Europe/Paris", "Europe/Podgorica", "Europe/Prague",
    "Europe/Riga", "Europe/Rome", "Europe/Samara", "Europe/San_Marino",
    "Europe/Sarajevo", "Europe/Saratov", "Europe/Simferopol", "Europe/Skopje",
    "Europe/Sofia", "Europe/Stockholm", "Europe/Tallinn", "Europe/Tirane",
    "Europe/Ulyanovsk", "Europe/Vaduz", "Europe/Vatican", "Europe/Vienna",
    "Europe/Vilnius", "Europe/Volgograd", "Europe/Warsaw", "Europe/Zagreb",
    "Europe/Zurich", "Indian/Antananarivo", "Indian/Chagos", "Indian/Christmas",
    "Indian/Cocos", "Indian/Comoro", "Indian/Kerguelen", "Indian/Mahe",
    "Indian/Maldives", "Indian/Mauritius", "Indian/Mayotte", "Indian/Reunion",
    "Pacific/Apia", "Pacific/Auckland", "Pacific/Bougainville", "Pacific/Chatham",
    "Pacific/Chuuk", "Pacific/Easter", "Pacific/Efate", "Pacific/Fakaofo",
    "Pacific/Fiji", "Pacific/Funafuti", "Pacific/Galapagos", "Pacific/Gambier",
    "Pacific/Guadalcanal", "Pacific/Guam", "Pacific/Honolulu", "Pacific/Kanton",
    "Pacific/Kiritimati", "Pacific/Kosrae", "Pacific/Kwajalein", "Pacific/Majuro",
    "Pacific/Marquesas", "Pacific/Midway", "Pacific/Nauru", "Pacific/Niue",
    "Pacific/Norfolk", "Pacific/Noumea", "Pacific/Pago_Pago", "Pacific/Palau",
    "Pacific/Pitcairn", "Pacific/Pohnpei", "Pacific/Port_Moresby", "Pacific/Rarotonga",
    "Pacific/Saipan", "Pacific/Tahiti", "Pacific/Tarawa", "Pacific/Tongatapu",
    "Pacific/Wake", "Pacific/Wallis", "UTC",
];

/// Each abbreviation in lowercase, in order, with its offset from UTC in seconds.
#[rustfmt::skip]
const ABBREVIATIONS: [(&str, i32); 144] = [
    ("a", 3600), ("acdt", 37800), ("acst", 34200), ("addt", -7200), ("adt", -10800), ("aedt", 39600),
    ("aest", 36000), ("ahdt", -32400), ("ahst", -36000), ("akdt", -28800), ("akst", -32400), ("amt", -13840),
    ("apt", -10800), ("ast", -14400), ("awdt", 32400), ("awst", 28800), ("awt", -10800), ("b", 7200),
    ("bdst", 7200), ("bdt", -36000), ("bmt", -14309), ("bst", 3600), ("c", 10800), ("cast", 34200),
    ("cat", 7200), ("cddt", -14400), ("cdt", -18000), ("cemt", 10800), ("cest", 7200), ("cet", 3600),
    ("chst", 36000), ("cmt", -15408), ("cpt", -18000), ("cst", -21600), ("cwt", -18000), ("d", 14400),
    ("dmt", -1521), ("e", 18000), ("eat", 10800), ("eddt", -10800), ("edt", -14400), ("eest", 10800),
    ("eet", 7200), ("emt", -26248), ("ept", -14400), ("est", -18000), ("ewt", -14400), ("f", 21600),
    ("ffmt", -14660), ("fmt", -4056), ("g", 25200), ("gdt", 39600), ("gmt", 0), ("gst", 36000),
    ("h", 28800), ("hdt", -34200), ("hkst", 32400), ("hkt", 28800), ("hmt", -19776), ("hpt", -34200),
    ("hst", -36000), ("hwt", -34200), ("i", 32400), ("iddt", 14400), ("idt", 10800), ("imt", 25025),
    ("ist", 7200), ("jdt", 36000), ("jmt", 8440), ("jst", 32400), ("k", 36000), ("kdt", 36000),
    ("kmt", 5736), ("kst", 30600), ("l", 39600), ("lst", 9394), ("m", 43200), ("mddt", -18000),
    ("mdst", 16279), ("mdt", -21600), ("mest", 7200), ("met", 3600), ("mmt", 9017), ("mpt", -21600),
    ("msd", 14400), ("msk", 10800), ("mst", -25200), ("mwt", -21600), ("n", -3600), ("nddt", -5400),
    ("ndt", -9052), ("npt", -9000), ("nst", -12600), ("nwt", -9000), ("nzdt", 46800), ("nzmt", 41400),
    ("nzst", 43200), ("o", -7200), ("p", -10800), ("pddt", -21600), ("pdt", -25200), ("pkst", 21600),
    ("pkt", 18000), ("plmt", 25590), ("pmt", -13236), ("ppmt", -17340), ("ppt", -25200), ("pst", -28800),
    ("pwt", -25200), ("q", -14400), ("qmt", -18840), ("r", -18000), ("rmt", 5794), ("s", -21600),
    ("sast", 7200), ("sdmt", -16800), ("sjmt", -20173), ("smt", -13884), ("sst", -39600), ("t", -25200),
    ("tbmt", 10751), ("tmt", 12344), ("u", -28800), ("uct", 0), ("utc", 0), ("v", -32400),
    ("w", -36000), ("wast", 7200), ("wat", 3600), ("wemt", 7200), ("west", 3600), ("wet", 0),
    ("wib", 25200), ("wit", 32400), ("wita", 28800), ("wmt", 5040), ("x", -39600), ("y", -43200),
    ("yddt", -25200), ("ydt", -28800), ("ypt", -28800), ("yst", -32400), ("ywt", -28800), ("z", 0),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_identifier_is_a_time_zone_the_database_knows() {
        for name in time_zone_identifiers() {
            assert!(jiff::tz::TimeZone::get(name).is_ok(), "{name}");
        }
        let mut sorted = IDENTIFIERS[..IDENTIFIERS.len() - 1].to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted, IDENTIFIERS[..IDENTIFIERS.len() - 1]);
        assert!(!IDENTIFIERS.contains(&"US/Eastern"), "an older name");
    }

    #[test]
    fn abbreviations_have_the_offsets_php_gives_them() {
        assert!(
            ABBREVIATIONS.windows(2).all(|pair| pair[0].0 < pair[1].0),
            "sorted for the search"
        );
        for (abbreviation, seconds) in [
            ("UTC", 0),
            ("gmt", 0),
            ("z", 0),
            ("EST", -18_000),
            ("EDT", -14_400),
            ("CEST", 7_200),
            ("JST", 32_400),
            ("KST", 30_600),
            ("a", 3_600),
        ] {
            assert_eq!(
                time_zone_abbreviation(abbreviation).map(Offset::seconds),
                Some(seconds),
                "{abbreviation}"
            );
        }
        for unknown in ["", "XYZ", "Asia/Seoul", "+09:00", "한국"] {
            assert!(time_zone_abbreviation(unknown).is_none(), "{unknown}");
        }
    }
}
