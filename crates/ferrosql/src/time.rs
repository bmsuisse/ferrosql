use crate::trie::{Trie, new_trie};
use std::collections::HashMap;

/// Converts a time format string using the supplied token mapping.
pub fn format_time(
    string: &str,
    mapping: &HashMap<String, String>,
    trie: Option<&Trie>,
) -> Option<String> {
    if string.is_empty() {
        return None;
    }
    let owned;
    let trie = match trie {
        Some(t) => t,
        None => {
            owned = new_trie(mapping.keys());
            &owned
        }
    };
    let chars: Vec<char> = string.chars().collect();
    let mut chunks: Vec<String> = Vec::new();
    let (mut start, mut end) = (0, 1);
    let mut current = trie;
    let mut sym: Option<String> = None;
    while end <= chars.len() {
        let character = chars[end - 1];
        let next = current.children.get(&character);
        let result = match next {
            None => crate::trie::TrieResult::Failed,
            Some(node) if node.terminal => crate::trie::TrieResult::Exists,
            Some(_) => crate::trie::TrieResult::Prefix,
        };
        if result == crate::trie::TrieResult::Failed {
            let chunk = if let Some(saved) = sym.take() {
                end -= 1;
                saved
            } else {
                end = start + 1;
                chars[start].to_string()
            };
            start += chunk.chars().count();
            chunks.push(chunk);
            current = trie;
        } else {
            current = next.unwrap_or(trie);
            if result == crate::trie::TrieResult::Exists {
                sym = Some(chars[start..end].iter().collect());
            }
        }
        end += 1;
        if result != crate::trie::TrieResult::Failed && end > chars.len() {
            chunks.push(chars[start..end - 1].iter().collect());
        }
    }
    Some(
        chunks
            .into_iter()
            .map(|chunk| mapping.get(&chunk).cloned().unwrap_or(chunk))
            .collect(),
    )
}

/// Returns 0, 3, or 6 according to the nonzero fractional precision in an ISO timestamp.
pub fn subsecond_precision(timestamp_literal: &str) -> u8 {
    let time = if timestamp_literal.len() >= 6
        && timestamp_literal
            .get(..6)
            .is_some_and(|prefix| prefix.chars().all(|c| c.is_ascii_digit()))
        && !timestamp_literal.contains(['T', ' '])
    {
        timestamp_literal
    } else if let Some((date, time)) = split_iso_datetime(timestamp_literal) {
        if !valid_iso_date(date) {
            return 0;
        }
        time
    } else {
        return 0;
    };
    let Some((hour, minute, second, fraction)) = parse_iso_time(time) else {
        return 0;
    };
    if hour > 23 || minute > 59 || second > 59 {
        return 0;
    }
    let Some(fraction) = fraction else {
        return 0;
    };
    let digits: String = fraction.chars().take(6).collect();
    let Ok(value) = digits.parse::<u32>() else {
        return 0;
    };
    let value = value * 10u32.pow((6 - digits.len()) as u32);
    if value == 0 {
        0
    } else if !value.is_multiple_of(1000) {
        6
    } else {
        3
    }
}

fn split_iso_datetime(value: &str) -> Option<(&str, &str)> {
    let bytes = value.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        if index > 0
            && !byte.is_ascii_digit()
            && *byte != b'-'
            && *byte != b'+'
            && index + 1 < bytes.len()
            && value[..index].len() == index
        {
            return Some((&value[..index], &value[index + 1..]));
        }
    }
    None
}

fn valid_iso_date(date: &str) -> bool {
    let parts: Vec<&str> = date.split('-').collect();
    if parts.len() != 3 {
        return false;
    }
    let (Ok(year), Ok(month), Ok(day)) = (
        parts[0].parse::<i32>(),
        parts[1].parse::<u32>(),
        parts[2].parse::<u32>(),
    ) else {
        return false;
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    month > 0 && month <= 12 && day > 0 && day <= days[(month - 1) as usize]
}

fn parse_iso_time(time: &str) -> Option<(u32, u32, u32, Option<&str>)> {
    let (clock, zone) = split_zone(time);
    let (hour, minute, second, fraction) = if clock.contains(':') {
        let pieces: Vec<&str> = clock.split(':').collect();
        if pieces.len() != 3 {
            return None;
        }
        let (sec, fraction) = split_fraction(pieces[2]);
        (pieces[0], pieces[1], sec, fraction)
    } else {
        let (sec, fraction) = split_fraction(clock.get(4..)?);
        (clock.get(..2)?, clock.get(2..4)?, sec, fraction)
    };
    let (Ok(hour), Ok(minute), Ok(second)) = (hour.parse(), minute.parse(), second.parse()) else {
        return None;
    };
    if let Some(f) = fraction
        && (f.is_empty() || !f.chars().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    if !zone.is_empty() && !valid_zone(zone) {
        return None;
    }
    Some((hour, minute, second, fraction))
}

fn split_fraction(value: &str) -> (&str, Option<&str>) {
    match value.find(['.', ',']) {
        Some(i) => (&value[..i], Some(&value[i + 1..])),
        None => (value, None),
    }
}
fn split_zone(value: &str) -> (&str, &str) {
    value
        .char_indices()
        .skip(1)
        .find(|(_, c)| *c == '+' || *c == '-')
        .map_or((value, ""), |(i, _)| (&value[..i], &value[i..]))
}
fn valid_zone(zone: &str) -> bool {
    let Some(signless) = zone.get(1..) else {
        return false;
    };
    let (clock, _) = signless.split_once(['.', ',']).unwrap_or((signless, ""));
    let digits: String = clock.chars().filter(|c| *c != ':').collect();
    if !digits.chars().all(|c| c.is_ascii_digit()) || ![2, 4].contains(&digits.len()) {
        return false;
    }
    let h = digits[..2].parse::<u32>().unwrap_or(99);
    let m = digits.get(2..).unwrap_or("00").parse::<u32>().unwrap_or(99);
    h <= 23 && m <= 59
}

pub static TIMEZONES: &[&str] = &[
    "africa/abidjan",
    "africa/accra",
    "africa/addis_ababa",
    "africa/algiers",
    "africa/asmara",
    "africa/asmera",
    "africa/bamako",
    "africa/bangui",
    "africa/banjul",
    "africa/bissau",
    "africa/blantyre",
    "africa/brazzaville",
    "africa/bujumbura",
    "africa/cairo",
    "africa/casablanca",
    "africa/ceuta",
    "africa/conakry",
    "africa/dakar",
    "africa/dar_es_salaam",
    "africa/djibouti",
    "africa/douala",
    "africa/el_aaiun",
    "africa/freetown",
    "africa/gaborone",
    "africa/harare",
    "africa/johannesburg",
    "africa/juba",
    "africa/kampala",
    "africa/khartoum",
    "africa/kigali",
    "africa/kinshasa",
    "africa/lagos",
    "africa/libreville",
    "africa/lome",
    "africa/luanda",
    "africa/lubumbashi",
    "africa/lusaka",
    "africa/malabo",
    "africa/maputo",
    "africa/maseru",
    "africa/mbabane",
    "africa/mogadishu",
    "africa/monrovia",
    "africa/nairobi",
    "africa/ndjamena",
    "africa/niamey",
    "africa/nouakchott",
    "africa/ouagadougou",
    "africa/porto-novo",
    "africa/sao_tome",
    "africa/timbuktu",
    "africa/tripoli",
    "africa/tunis",
    "africa/windhoek",
    "america/adak",
    "america/anchorage",
    "america/anguilla",
    "america/antigua",
    "america/araguaina",
    "america/argentina/buenos_aires",
    "america/argentina/catamarca",
    "america/argentina/comodrivadavia",
    "america/argentina/cordoba",
    "america/argentina/jujuy",
    "america/argentina/la_rioja",
    "america/argentina/mendoza",
    "america/argentina/rio_gallegos",
    "america/argentina/salta",
    "america/argentina/san_juan",
    "america/argentina/san_luis",
    "america/argentina/tucuman",
    "america/argentina/ushuaia",
    "america/aruba",
    "america/asuncion",
    "america/atikokan",
    "america/atka",
    "america/bahia",
    "america/bahia_banderas",
    "america/barbados",
    "america/belem",
    "america/belize",
    "america/blanc-sablon",
    "america/boa_vista",
    "america/bogota",
    "america/boise",
    "america/buenos_aires",
    "america/cambridge_bay",
    "america/campo_grande",
    "america/cancun",
    "america/caracas",
    "america/catamarca",
    "america/cayenne",
    "america/cayman",
    "america/chicago",
    "america/chihuahua",
    "america/ciudad_juarez",
    "america/coral_harbour",
    "america/cordoba",
    "america/costa_rica",
    "america/creston",
    "america/cuiaba",
    "america/curacao",
    "america/danmarkshavn",
    "america/dawson",
    "america/dawson_creek",
    "america/denver",
    "america/detroit",
    "america/dominica",
    "america/edmonton",
    "america/eirunepe",
    "america/el_salvador",
    "america/ensenada",
    "america/fort_nelson",
    "america/fort_wayne",
    "america/fortaleza",
    "america/glace_bay",
    "america/godthab",
    "america/goose_bay",
    "america/grand_turk",
    "america/grenada",
    "america/guadeloupe",
    "america/guatemala",
    "america/guayaquil",
    "america/guyana",
    "america/halifax",
    "america/havana",
    "america/hermosillo",
    "america/indiana/indianapolis",
    "america/indiana/knox",
    "america/indiana/marengo",
    "america/indiana/petersburg",
    "america/indiana/tell_city",
    "america/indiana/vevay",
    "america/indiana/vincennes",
    "america/indiana/winamac",
    "america/indianapolis",
    "america/inuvik",
    "america/iqaluit",
    "america/jamaica",
    "america/jujuy",
    "america/juneau",
    "america/kentucky/louisville",
    "america/kentucky/monticello",
    "america/knox_in",
    "america/kralendijk",
    "america/la_paz",
    "america/lima",
    "america/los_angeles",
    "america/louisville",
    "america/lower_princes",
    "america/maceio",
    "america/managua",
    "america/manaus",
    "america/marigot",
    "america/martinique",
    "america/matamoros",
    "america/mazatlan",
    "america/mendoza",
    "america/menominee",
    "america/merida",
    "america/metlakatla",
    "america/mexico_city",
    "america/miquelon",
    "america/moncton",
    "america/monterrey",
    "america/montevideo",
    "america/montreal",
    "america/montserrat",
    "america/nassau",
    "america/new_york",
    "america/nipigon",
    "america/nome",
    "america/noronha",
    "america/north_dakota/beulah",
    "america/north_dakota/center",
    "america/north_dakota/new_salem",
    "america/nuuk",
    "america/ojinaga",
    "america/panama",
    "america/pangnirtung",
    "america/paramaribo",
    "america/phoenix",
    "america/port-au-prince",
    "america/port_of_spain",
    "america/porto_acre",
    "america/porto_velho",
    "america/puerto_rico",
    "america/punta_arenas",
    "america/rainy_river",
    "america/rankin_inlet",
    "america/recife",
    "america/regina",
    "america/resolute",
    "america/rio_branco",
    "america/rosario",
    "america/santa_isabel",
    "america/santarem",
    "america/santiago",
    "america/santo_domingo",
    "america/sao_paulo",
    "america/scoresbysund",
    "america/shiprock",
    "america/sitka",
    "america/st_barthelemy",
    "america/st_johns",
    "america/st_kitts",
    "america/st_lucia",
    "america/st_thomas",
    "america/st_vincent",
    "america/swift_current",
    "america/tegucigalpa",
    "america/thule",
    "america/thunder_bay",
    "america/tijuana",
    "america/toronto",
    "america/tortola",
    "america/vancouver",
    "america/virgin",
    "america/whitehorse",
    "america/winnipeg",
    "america/yakutat",
    "america/yellowknife",
    "antarctica/casey",
    "antarctica/davis",
    "antarctica/dumontdurville",
    "antarctica/macquarie",
    "antarctica/mawson",
    "antarctica/mcmurdo",
    "antarctica/palmer",
    "antarctica/rothera",
    "antarctica/south_pole",
    "antarctica/syowa",
    "antarctica/troll",
    "antarctica/vostok",
    "arctic/longyearbyen",
    "asia/aden",
    "asia/almaty",
    "asia/amman",
    "asia/anadyr",
    "asia/aqtau",
    "asia/aqtobe",
    "asia/ashgabat",
    "asia/ashkhabad",
    "asia/atyrau",
    "asia/baghdad",
    "asia/bahrain",
    "asia/baku",
    "asia/bangkok",
    "asia/barnaul",
    "asia/beirut",
    "asia/bishkek",
    "asia/brunei",
    "asia/calcutta",
    "asia/chita",
    "asia/choibalsan",
    "asia/chongqing",
    "asia/chungking",
    "asia/colombo",
    "asia/dacca",
    "asia/damascus",
    "asia/dhaka",
    "asia/dili",
    "asia/dubai",
    "asia/dushanbe",
    "asia/famagusta",
    "asia/gaza",
    "asia/harbin",
    "asia/hebron",
    "asia/ho_chi_minh",
    "asia/hong_kong",
    "asia/hovd",
    "asia/irkutsk",
    "asia/istanbul",
    "asia/jakarta",
    "asia/jayapura",
    "asia/jerusalem",
    "asia/kabul",
    "asia/kamchatka",
    "asia/karachi",
    "asia/kashgar",
    "asia/kathmandu",
    "asia/katmandu",
    "asia/khandyga",
    "asia/kolkata",
    "asia/krasnoyarsk",
    "asia/kuala_lumpur",
    "asia/kuching",
    "asia/kuwait",
    "asia/macao",
    "asia/macau",
    "asia/magadan",
    "asia/makassar",
    "asia/manila",
    "asia/muscat",
    "asia/nicosia",
    "asia/novokuznetsk",
    "asia/novosibirsk",
    "asia/omsk",
    "asia/oral",
    "asia/phnom_penh",
    "asia/pontianak",
    "asia/pyongyang",
    "asia/qatar",
    "asia/qostanay",
    "asia/qyzylorda",
    "asia/rangoon",
    "asia/riyadh",
    "asia/saigon",
    "asia/sakhalin",
    "asia/samarkand",
    "asia/seoul",
    "asia/shanghai",
    "asia/singapore",
    "asia/srednekolymsk",
    "asia/taipei",
    "asia/tashkent",
    "asia/tbilisi",
    "asia/tehran",
    "asia/tel_aviv",
    "asia/thimbu",
    "asia/thimphu",
    "asia/tokyo",
    "asia/tomsk",
    "asia/ujung_pandang",
    "asia/ulaanbaatar",
    "asia/ulan_bator",
    "asia/urumqi",
    "asia/ust-nera",
    "asia/vientiane",
    "asia/vladivostok",
    "asia/yakutsk",
    "asia/yangon",
    "asia/yekaterinburg",
    "asia/yerevan",
    "atlantic/azores",
    "atlantic/bermuda",
    "atlantic/canary",
    "atlantic/cape_verde",
    "atlantic/faeroe",
    "atlantic/faroe",
    "atlantic/jan_mayen",
    "atlantic/madeira",
    "atlantic/reykjavik",
    "atlantic/south_georgia",
    "atlantic/st_helena",
    "atlantic/stanley",
    "australia/act",
    "australia/adelaide",
    "australia/brisbane",
    "australia/broken_hill",
    "australia/canberra",
    "australia/currie",
    "australia/darwin",
    "australia/eucla",
    "australia/hobart",
    "australia/lhi",
    "australia/lindeman",
    "australia/lord_howe",
    "australia/melbourne",
    "australia/nsw",
    "australia/north",
    "australia/perth",
    "australia/queensland",
    "australia/south",
    "australia/sydney",
    "australia/tasmania",
    "australia/victoria",
    "australia/west",
    "australia/yancowinna",
    "brazil/acre",
    "brazil/denoronha",
    "brazil/east",
    "brazil/west",
    "cet",
    "cst6cdt",
    "canada/atlantic",
    "canada/central",
    "canada/eastern",
    "canada/mountain",
    "canada/newfoundland",
    "canada/pacific",
    "canada/saskatchewan",
    "canada/yukon",
    "chile/continental",
    "chile/easterisland",
    "cuba",
    "eet",
    "est",
    "est5edt",
    "egypt",
    "eire",
    "etc/gmt",
    "etc/gmt+0",
    "etc/gmt+1",
    "etc/gmt+10",
    "etc/gmt+11",
    "etc/gmt+12",
    "etc/gmt+2",
    "etc/gmt+3",
    "etc/gmt+4",
    "etc/gmt+5",
    "etc/gmt+6",
    "etc/gmt+7",
    "etc/gmt+8",
    "etc/gmt+9",
    "etc/gmt-0",
    "etc/gmt-1",
    "etc/gmt-10",
    "etc/gmt-11",
    "etc/gmt-12",
    "etc/gmt-13",
    "etc/gmt-14",
    "etc/gmt-2",
    "etc/gmt-3",
    "etc/gmt-4",
    "etc/gmt-5",
    "etc/gmt-6",
    "etc/gmt-7",
    "etc/gmt-8",
    "etc/gmt-9",
    "etc/gmt0",
    "etc/greenwich",
    "etc/uct",
    "etc/utc",
    "etc/universal",
    "etc/zulu",
    "europe/amsterdam",
    "europe/andorra",
    "europe/astrakhan",
    "europe/athens",
    "europe/belfast",
    "europe/belgrade",
    "europe/berlin",
    "europe/bratislava",
    "europe/brussels",
    "europe/bucharest",
    "europe/budapest",
    "europe/busingen",
    "europe/chisinau",
    "europe/copenhagen",
    "europe/dublin",
    "europe/gibraltar",
    "europe/guernsey",
    "europe/helsinki",
    "europe/isle_of_man",
    "europe/istanbul",
    "europe/jersey",
    "europe/kaliningrad",
    "europe/kiev",
    "europe/kirov",
    "europe/kyiv",
    "europe/lisbon",
    "europe/ljubljana",
    "europe/london",
    "europe/luxembourg",
    "europe/madrid",
    "europe/malta",
    "europe/mariehamn",
    "europe/minsk",
    "europe/monaco",
    "europe/moscow",
    "europe/nicosia",
    "europe/oslo",
    "europe/paris",
    "europe/podgorica",
    "europe/prague",
    "europe/riga",
    "europe/rome",
    "europe/samara",
    "europe/san_marino",
    "europe/sarajevo",
    "europe/saratov",
    "europe/simferopol",
    "europe/skopje",
    "europe/sofia",
    "europe/stockholm",
    "europe/tallinn",
    "europe/tirane",
    "europe/tiraspol",
    "europe/ulyanovsk",
    "europe/uzhgorod",
    "europe/vaduz",
    "europe/vatican",
    "europe/vienna",
    "europe/vilnius",
    "europe/volgograd",
    "europe/warsaw",
    "europe/zagreb",
    "europe/zaporozhye",
    "europe/zurich",
    "gb",
    "gb-eire",
    "gmt",
    "gmt+0",
    "gmt-0",
    "gmt0",
    "greenwich",
    "hst",
    "hongkong",
    "iceland",
    "indian/antananarivo",
    "indian/chagos",
    "indian/christmas",
    "indian/cocos",
    "indian/comoro",
    "indian/kerguelen",
    "indian/mahe",
    "indian/maldives",
    "indian/mauritius",
    "indian/mayotte",
    "indian/reunion",
    "iran",
    "israel",
    "jamaica",
    "japan",
    "kwajalein",
    "libya",
    "met",
    "mst",
    "mst7mdt",
    "mexico/bajanorte",
    "mexico/bajasur",
    "mexico/general",
    "nz",
    "nz-chat",
    "navajo",
    "prc",
    "pst8pdt",
    "pacific/apia",
    "pacific/auckland",
    "pacific/bougainville",
    "pacific/chatham",
    "pacific/chuuk",
    "pacific/easter",
    "pacific/efate",
    "pacific/enderbury",
    "pacific/fakaofo",
    "pacific/fiji",
    "pacific/funafuti",
    "pacific/galapagos",
    "pacific/gambier",
    "pacific/guadalcanal",
    "pacific/guam",
    "pacific/honolulu",
    "pacific/johnston",
    "pacific/kanton",
    "pacific/kiritimati",
    "pacific/kosrae",
    "pacific/kwajalein",
    "pacific/majuro",
    "pacific/marquesas",
    "pacific/midway",
    "pacific/nauru",
    "pacific/niue",
    "pacific/norfolk",
    "pacific/noumea",
    "pacific/pago_pago",
    "pacific/palau",
    "pacific/pitcairn",
    "pacific/pohnpei",
    "pacific/ponape",
    "pacific/port_moresby",
    "pacific/rarotonga",
    "pacific/saipan",
    "pacific/samoa",
    "pacific/tahiti",
    "pacific/tarawa",
    "pacific/tongatapu",
    "pacific/truk",
    "pacific/wake",
    "pacific/wallis",
    "pacific/yap",
    "poland",
    "portugal",
    "roc",
    "rok",
    "singapore",
    "turkey",
    "uct",
    "us/alaska",
    "us/aleutian",
    "us/arizona",
    "us/central",
    "us/east-indiana",
    "us/eastern",
    "us/hawaii",
    "us/indiana-starke",
    "us/michigan",
    "us/mountain",
    "us/pacific",
    "us/samoa",
    "utc",
    "universal",
    "w-su",
    "wet",
    "zulu",
];

/// Checks whether a timezone name is in the bundled IANA vocabulary, ignoring ASCII case.
pub fn is_timezone(name: &str) -> bool {
    TIMEZONES.contains(&name.to_ascii_lowercase().as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    #[test]
    fn test_format_time() {
        assert_eq!(format_time("", &map(&[]), None), None);
        assert_eq!(format_time(" ", &map(&[]), None).as_deref(), Some(" "));
        let mapping = map(&[("a", "b"), ("aa", "c")]);
        assert_eq!(format_time("a", &mapping, None).as_deref(), Some("b"));
        assert_eq!(format_time("aa", &mapping, None).as_deref(), Some("c"));
        assert_eq!(
            format_time("aaada", &mapping, None).as_deref(),
            Some("cbdb")
        );
        assert_eq!(format_time("da", &mapping, None).as_deref(), Some("db"));
        for (mapping, input) in [
            (map(&[("a", "X"), ("aaa", "Y")]), "aa"),
            (map(&[("c", "X"), ("ccc", "Y")]), "cc"),
            (map(&[("c", "X"), ("caa", "Y")]), "ca"),
            (map(&[("b", "X"), ("cbb", "Y")]), "cb"),
        ] {
            assert_eq!(format_time(input, &mapping, None).as_deref(), Some(input));
        }
    }

    #[test]
    fn test_subsecond_precision() {
        assert_eq!(6, subsecond_precision("2023-01-01 12:13:14.123456+00:00"));
        assert_eq!(6, subsecond_precision("2023-01-01 12:13:14.000123+00:00"));
        assert_eq!(6, subsecond_precision("2023-01-01 12:13:14.000001+00:00"));
        assert_eq!(3, subsecond_precision("2023-01-01 12:13:14.123+00:00"));
        assert_eq!(0, subsecond_precision("2023-01-01 12:13:14+00:00"));
        assert_eq!(0, subsecond_precision("2023-01-01 12:13:14"));
        assert_eq!(0, subsecond_precision("garbage"));
    }

    #[test]
    fn subsecond_precision_python311() {
        assert_eq!(
            6,
            subsecond_precision("2023-01-01 12:13:14.123456789+00:00")
        );
        assert_eq!(6, subsecond_precision("2023-01-01 12:13:14.12345+00:00"));
        assert_eq!(6, subsecond_precision("2023-01-01 12:13:14.1234+00:00"));
        assert_eq!(3, subsecond_precision("2023-01-01 12:13:14.12+00:00"));
        assert_eq!(3, subsecond_precision("2023-01-01 12:13:14.1+00:00"));
        assert_eq!(3, subsecond_precision("121314.123"));
        assert_eq!(3, subsecond_precision("2023-01-01 12:13:14,123"));
        assert_eq!(0, subsecond_precision("2023-13-45 12:13:14.5"));
        assert_eq!(0, subsecond_precision("2023-01-01 99:99:99.123"));
        assert_eq!(0, subsecond_precision("x y:z:00.1"));
        assert_eq!(0, subsecond_precision("2023-01-01 12:13:14.123junk"));
    }

    #[test]
    fn doctest_format_time() {
        assert_eq!(
            format_time("%Y", &map(&[("%Y", "YYYY")]), None).as_deref(),
            Some("YYYY")
        );
    }
}
