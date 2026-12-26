//! Invented rows that look real, to try queries on a table with volume.
//!
//! Every column has a [`Maker`], guessed from its name and type. The rows
//! respect lengths, foreign keys and unique columns, and go in one transaction.

use std::collections::HashSet;
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::convert::Type;
use crate::driver::sqlserver;
use crate::driver::DatabaseDriver;
use crate::import::ImportBatch;
use crate::schema::Schema;
use crate::structure::Structure;
use crate::types::base_type;
use crate::{design, DbError, DriverKind, QueryOptions, Row, TableRef, Value};

/// Most rows that are added at a time.
pub const MAX_ROWS: u64 = 1_000_000;
const BATCH_ROWS: u64 = 500;
/// Rows of another table, or values of this one, to choose from.
const POOL: usize = 10_000;
/// How often to look for a value that is not taken.
const TRIES: u64 = 200;

macro_rules! makers {
    ($($name:ident $label:literal,)*) => {
        /// What to write in a column.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Maker { $($name,)* }

        impl Maker {
            const ALL: &'static [Self] = &[$(Self::$name,)*];

            pub fn label(self) -> &'static str {
                match self { $(Self::$name => $label,)* }
            }
        }
    };
}

makers! {
    Default "Default or NULL",
    Reference "A row of the other table",
    Existing "Values already there",
    Choice "One of its values",
    Counter "Next number",
    FirstName "First name",
    LastName "Last name",
    FullName "Full name",
    Username "User name",
    Email "Email",
    Phone "Phone",
    Company "Company",
    City "City",
    Country "Country",
    Address "Address",
    PostalCode "Postal code",
    Url "Web address",
    Product "Product",
    Status "Status",
    Color "Color",
    Currency "Currency",
    Code "Code",
    Words "Words",
    Sentence "Sentence",
    Number "Number",
    Amount "Amount",
    Percent "Percentage",
    Rating "Rating from 1 to 5",
    Age "Age",
    Year "Year",
    Latitude "Latitude",
    Longitude "Longitude",
    Boolean "Yes or no",
    Date "Recent date",
    DateTime "Recent date and time",
    BirthDate "Birth date",
    Time "Time",
    Uuid "UUID",
    Json "JSON",
    Bytes "Bytes",
}

impl fmt::Display for Maker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// The text of a list that is the same for every row.
const FIRST: [&str; 40] = [
    "Anna", "Marc", "Julia", "David", "Laura", "Daniel", "Emma", "Lucas", "Sofia", "Hugo", "Maria", "Paul",
    "Nora", "Adam", "Clara", "Leo", "Alice", "Oscar", "Eva", "Martin", "Irene", "Simon", "Olivia", "Victor",
    "Marta", "Thomas", "Elena", "Samuel", "Grace", "Omar", "Lucy", "Ivan", "Helena", "Peter", "Carla",
    "Noah", "Amira", "Felix", "Ruth", "Kenji",
];
const LAST: [&str; 40] = [
    "Soler", "Garcia", "Smith", "Muller", "Rossi", "Martin", "Silva", "Novak", "Jensen", "Kowalski", "Vidal",
    "Lopez", "Brown", "Weber", "Bianchi", "Dubois", "Costa", "Horvat", "Larsen", "Nowak", "Ferrer", "Torres",
    "Wilson", "Fischer", "Romano", "Laurent", "Santos", "Kral", "Berg", "Mazur", "Roca", "Navarro", "Taylor",
    "Wagner", "Greco", "Moreau", "Pereira", "Tanaka", "Haddad", "Okafor",
];
const PLACES: [(&str, &str, &str); 20] = [
    ("Barcelona", "Spain", "ES"),
    ("Madrid", "Spain", "ES"),
    ("Girona", "Spain", "ES"),
    ("London", "United Kingdom", "GB"),
    ("Bristol", "United Kingdom", "GB"),
    ("Berlin", "Germany", "DE"),
    ("Hamburg", "Germany", "DE"),
    ("Paris", "France", "FR"),
    ("Lyon", "France", "FR"),
    ("Rome", "Italy", "IT"),
    ("Turin", "Italy", "IT"),
    ("Lisbon", "Portugal", "PT"),
    ("Porto", "Portugal", "PT"),
    ("Copenhagen", "Denmark", "DK"),
    ("Warsaw", "Poland", "PL"),
    ("Prague", "Czechia", "CZ"),
    ("Boston", "United States", "US"),
    ("Chicago", "United States", "US"),
    ("Toronto", "Canada", "CA"),
    ("Osaka", "Japan", "JP"),
];
const STREETS: [&str; 12] = [
    "Main Street",
    "Oak Avenue",
    "Station Road",
    "Mill Lane",
    "Park Street",
    "Harbour Road",
    "Church Street",
    "Garden Avenue",
    "River Road",
    "Market Square",
    "Hill Street",
    "School Lane",
];
const TRADES: [&str; 12] = [
    "Foods",
    "Logistics",
    "Studio",
    "Systems",
    "Textiles",
    "Energy",
    "Books",
    "Travel",
    "Labs",
    "Furniture",
    "Foundry",
    "Partners",
];
const QUALITIES: [&str; 20] = [
    "Oak", "Linen", "Steel", "Classic", "Compact", "Ceramic", "Wool", "Folding", "Glass", "Cotton", "Bamboo",
    "Copper", "Slim", "Leather", "Round", "Portable", "Marble", "Double", "Light", "Walnut",
];
const THINGS: [&str; 20] = [
    "lamp", "chair", "desk", "backpack", "mug", "notebook", "clock", "blanket", "kettle", "shelf", "bottle",
    "mirror", "basket", "speaker", "wallet", "cushion", "vase", "stool", "tray", "umbrella",
];
const WORDS: [&str; 32] = [
    "river", "early", "stone", "north", "quiet", "paper", "summer", "round", "field", "simple", "winter",
    "bright", "table", "green", "small", "garden", "open", "silver", "morning", "bridge", "clear", "wide",
    "forest", "slow", "window", "island", "warm", "letter", "steady", "harbour", "light", "orange",
];
const STATUSES: [&str; 5] = ["active", "pending", "completed", "cancelled", "archived"];
const COLORS: [&str; 10] = [
    "red", "blue", "green", "black", "white", "yellow", "grey", "orange", "purple", "brown",
];
const CURRENCIES: [&str; 6] = ["EUR", "USD", "GBP", "CHF", "JPY", "CAD"];

/// One column of the table.
#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub name: String,
    pub data_type: String,
    pub maker: Maker,
    /// The makers that fit its type.
    pub choices: Vec<Maker>,
    /// `customers.id`, when it is a foreign key.
    pub refers: Option<String>,
    kind: Type,
    nullable: bool,
    /// The database can do without a value.
    optional: bool,
    /// Most characters or bytes.
    length: Option<usize>,
    /// The values of an enum.
    labels: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
struct Link {
    fields: Vec<usize>,
    table: TableRef,
    columns: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    kind: DriverKind,
    pub table: TableRef,
    pub fields: Vec<Field>,
    links: Vec<Link>,
    /// The columns that cannot repeat, by themselves or together.
    unique: Vec<Vec<usize>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Rows written so far.
    Running(u64),
    Done(u64),
    Cancelled,
    Failed(String),
}

impl Plan {
    pub fn new(
        kind: DriverKind,
        table: &TableRef,
        schema: &Schema,
        structure: &Structure,
    ) -> Result<Self, String> {
        let place = schema.tables.iter().position(|entity| entity.table == *table);
        let place = place.ok_or("This table no longer exists. Refresh the tables.")?;
        let columns = &schema.tables[place].columns;
        let find = |name: &str| {
            columns
                .iter()
                .position(|column| column.name.eq_ignore_ascii_case(name))
        };

        let mut links = Vec::new();
        for key in &schema.keys {
            let Some(first) = key.first().filter(|link| link.from.table == place) else {
                continue;
            };
            let parent = &schema.tables[first.to.table];
            links.push(Link {
                fields: key.iter().map(|link| link.from.column).collect(),
                table: parent.table.clone(),
                columns: key
                    .iter()
                    .map(|link| parent.columns[link.to.column].name.clone())
                    .collect(),
            });
        }

        let mut unique: Vec<Vec<usize>> = Vec::new();
        // In ClickHouse a key only sorts.
        if kind != DriverKind::ClickHouse {
            for item in structure.keys.iter().chain(&structure.indexes) {
                let is_unique = ["PRIMARY KEY", "UNIQUE"]
                    .iter()
                    .any(|word| item.detail.starts_with(word));
                let Some((_, names)) = item.detail.split_once('(').filter(|_| is_unique) else {
                    continue;
                };
                let names = names.split(')').next().unwrap_or_default().split(',');
                let set = names.map(|name| find(name.trim().trim_matches(['"', '`', '[', ']'])));
                // An index on an expression is left to the database.
                if let Some(set) = set.collect::<Option<Vec<_>>>() {
                    unique.push(set);
                }
            }
            let key: Vec<_> = (0..columns.len()).filter(|&at| columns[at].primary_key).collect();
            if !key.is_empty() && !unique.iter().any(|set| same(set, &key)) {
                unique.push(key);
            }
        }

        let mut fields = Vec::new();
        for (at, info) in columns.iter().enumerate() {
            let found = design::definition(kind, &structure.parts.create, &info.name);
            let (data_type, rest) = found.unwrap_or((info.data_type.clone(), String::new()));
            let whole = format!("{data_type} {rest}").to_lowercase();
            let key = info.primary_key && columns.iter().filter(|c| c.primary_key).count() == 1;
            let automatic = structure.parts.computed.contains(&info.name)
                || ["identity", "auto_increment", "generated", "nextval("]
                    .iter()
                    .any(|word| whole.contains(word))
                || data_type.ends_with("serial")
                || kind.is_sqlite() && key && data_type.eq_ignore_ascii_case("integer");
            let refers = links.iter().find_map(|link| {
                let column = link.fields.iter().position(|&field| field == at)?;
                Some(format!("{}.{}", link.table.display_name(), link.columns[column]))
            });
            let numbers = data_type.split_once('(').map(|(_, rest)| rest);
            let mut field = Field {
                name: info.name.clone(),
                kind: Type::of(kind, &info.data_type),
                maker: Maker::Default,
                choices: vec![Maker::Default],
                refers,
                optional: info.nullable || kind == DriverKind::ClickHouse || whole.contains("default"),
                nullable: info.nullable && !info.primary_key && !unique.iter().any(|set| set.contains(&at)),
                length: numbers.and_then(|rest| rest.split([',', ')', ' ']).next()?.parse().ok()),
                labels: labels(&info.data_type, &data_type, &structure.parts.before),
                data_type,
            };
            if !automatic {
                let alone = unique.iter().any(|set| *set == [at]);
                field.choose(kind, &table.name, alone);
            }
            fields.push(field);
        }
        Ok(Self {
            kind,
            table: table.clone(),
            fields,
            links,
            unique,
        })
    }

    /// A few values for each column, to see what it would write.
    pub fn examples(&self) -> Vec<String> {
        let mut rng = Rng(7);
        let rows: Vec<Row> = (0..3)
            .map(|at| {
                let about = About::new(&mut rng);
                let fields = self.fields.iter();
                fields.map(|field| field.make(at + 1, &about, &mut rng)).collect()
            })
            .collect();
        let example = |(at, field): (usize, &Field)| match field.maker {
            Maker::Default if field.choices.len() == 1 => "The database fills it in".into(),
            Maker::Default => String::new(),
            Maker::Existing => "From the rows of this table".into(),
            Maker::Counter => "After the highest one".into(),
            Maker::Reference => format!("From {}", field.refers.as_deref().unwrap_or("the other table")),
            _ => {
                let values: Vec<_> = rows.iter().map(|row| row[at].preview(30)).collect();
                values.join("  ·  ")
            }
        };
        self.fields.iter().enumerate().map(example).collect()
    }
}

fn same(a: &[usize], b: &[usize]) -> bool {
    a.iter().collect::<HashSet<_>>() == b.iter().collect::<HashSet<_>>()
}

/// The values of an enum, written in its type or in the statement that creates it.
fn labels(name: &str, data_type: &str, before: &[String]) -> Vec<String> {
    let bare = base_type(data_type).to_ascii_lowercase();
    let list = if bare.starts_with("enum") || bare.starts_with("set(") {
        data_type.split_once('(').map(|(_, list)| list)
    } else {
        let name = name.rsplit('.').next().unwrap_or(name).trim_matches('"');
        before.iter().find_map(|statement| {
            let (head, list) = statement.split_once(" AS ENUM (")?;
            let own = head.rsplit('.').next()?.trim_matches('"');
            (own == name).then_some(list)
        })
    };
    let mut out = Vec::new();
    let mut rest = list.unwrap_or_default();
    while let Some((_, after)) = rest.split_once('\'') {
        let mut label = String::new();
        let mut chars = after.char_indices().peekable();
        rest = "";
        while let Some((at, c)) = chars.next() {
            if c != '\'' {
                label.push(c);
            } else if chars.next_if(|(_, c)| *c == '\'').is_some() {
                label.push('\'');
            } else {
                rest = &after[at + 1..];
                break;
            }
        }
        out.push(label);
    }
    out
}

impl Field {
    /// Sets the makers that fit, and the one that its name suggests.
    fn choose(&mut self, kind: DriverKind, table: &str, unique: bool) {
        use Maker::*;
        let bare = base_type(&self.data_type).to_ascii_lowercase();
        let is_text = ["char", "text", "clob", "string", "name", "enum"]
            .iter()
            .any(|word| bare.contains(word))
            || kind.is_sqlite();
        let known = !bare.contains('[')
            && !bare.starts_with("array")
            && (!matches!(self.kind, Type::Text(_)) || is_text || !self.labels.is_empty());
        let is_bit = kind == DriverKind::MySql && bare.starts_with("bit");
        let fits = |maker: Maker| match maker {
            Default => self.optional || !known,
            Existing => true,
            Reference => self.refers.is_some(),
            Choice => !self.labels.is_empty(),
            _ if !known || !self.labels.is_empty() || is_bit => false,
            Counter | Number | Percent | Rating | Age | Year => {
                matches!(
                    self.kind,
                    Type::Int(_) | Type::Decimal(_) | Type::Real | Type::Double
                )
            }
            Amount | Latitude | Longitude => {
                matches!(
                    self.kind,
                    Type::Int(_) | Type::Decimal(_) | Type::Real | Type::Double
                )
            }
            Boolean => matches!(self.kind, Type::Bool | Type::Int(_)),
            Date | DateTime | BirthDate => matches!(
                self.kind,
                Type::Date | Type::DateTime | Type::Moment | Type::Text(_)
            ),
            Time => matches!(self.kind, Type::Time | Type::Text(_)),
            Uuid => matches!(self.kind, Type::Uuid | Type::Text(_)),
            Json => matches!(self.kind, Type::Json | Type::Text(_)),
            Bytes => self.kind == Type::Bytes,
            _ => matches!(self.kind, Type::Text(_)),
        };
        self.choices = Maker::ALL.iter().copied().filter(|maker| fits(*maker)).collect();
        let guessed = if self.refers.is_some() {
            Reference
        } else if !self.labels.is_empty() {
            Choice
        } else if unique && self.choices.contains(&Counter) {
            Counter
        } else {
            guess(&self.name, table, self.kind, &bare)
        };
        self.maker = match self.choices.contains(&guessed) {
            true => guessed,
            false => self.choices[0],
        };
    }

    /// `at` counts from 1. Only the makers that need nothing from the database.
    fn make(&self, at: u64, about: &About, rng: &mut Rng) -> Value {
        use Maker::*;
        let text = match self.maker {
            Default | Reference | Existing => return Value::Null,
            Boolean => return Value::Bool(rng.below(3) > 0),
            Counter => return Value::Int(at as i64),
            Bytes => {
                let length = self.length.unwrap_or(16).clamp(1, 16);
                return Value::Bytes((0..length).map(|_| rng.below(256) as u8).collect());
            }
            Choice => rng.pick(&self.labels).cloned().unwrap_or_default(),
            FirstName => about.first.into(),
            LastName => about.last.into(),
            FullName => format!("{} {}", about.first, about.last),
            Username => format!("{}{}", about.first, &about.last[..1]).to_lowercase(),
            // This domain never belongs to anyone.
            Email => format!("{}.{}@example.com", about.first, about.last).to_lowercase(),
            // Neither do these numbers.
            Phone => format!("+1 {}-555-01{:02}", 201 + rng.below(780), rng.below(100)),
            Company => format!("{} {}", about.last, rng.one(&TRADES)),
            City => about.place.0.into(),
            Country if self.length.is_some_and(|length| length < 15) => about.place.2.into(),
            Country => about.place.1.into(),
            Address => format!("{} {}", 1 + rng.below(180), rng.one(&STREETS)),
            PostalCode => format!("{:05}", 1_000 + rng.below(98_000)),
            Url => format!("https://example.com/{}-{}", rng.one(&WORDS), rng.one(&THINGS)),
            Product => format!("{} {}", rng.one(&QUALITIES), rng.one(&THINGS)),
            Status => rng.one(&STATUSES).into(),
            Color => rng.one(&COLORS).into(),
            Currency => rng.one(&CURRENCIES).into(),
            Code => {
                let letters = (0..3).map(|_| char::from(b'A' + rng.below(26) as u8));
                let letters: String = letters.collect();
                format!("{letters}-{:05}", rng.below(100_000))
            }
            Words => format!("{} {}", rng.one(&WORDS), rng.one(&WORDS)),
            Sentence => {
                let count = 5 + rng.below(9);
                let words: Vec<_> = (0..count).map(|_| rng.one(&WORDS)).collect();
                let text = words.join(" ");
                format!("{}{}.", text[..1].to_uppercase(), &text[1..])
            }
            Number => (1 + rng.below(100)).to_string(),
            Percent => rng.below(101).to_string(),
            Rating => (1 + rng.below(5)).to_string(),
            Age => (18 + rng.below(63)).to_string(),
            Year => (1980 + rng.below(47)).to_string(),
            Amount => self.amount(rng),
            Latitude => self.degrees(90, rng),
            Longitude => self.degrees(180, rng),
            Date | DateTime => {
                let mut seconds = about.seconds;
                // It cannot be over before it starts.
                if tokens(&self.name)
                    .iter()
                    .any(|word| LATER.contains(&word.as_str()))
                {
                    seconds += rng.below(10 * DAY);
                }
                let day = date((seconds / DAY) as i64);
                let rest = seconds % DAY;
                match self.maker {
                    Date => day,
                    _ => format!("{day} {:02}:{:02}:{:02}", rest / 3600, rest / 60 % 60, rest % 60),
                }
            }
            BirthDate => date((about.seconds / DAY) as i64 - 365 * 19 - rng.below(365 * 60) as i64),
            Time => format!("{:02}:{:02}:00", 7 + rng.below(14), 5 * rng.below(12)),
            Uuid => {
                let (a, b) = (rng.next(), rng.next());
                format!(
                    "{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}",
                    a >> 32,
                    a >> 16 & 0xffff,
                    a & 0xfff,
                    0x8000 | b >> 48 & 0x3fff,
                    b & 0xffff_ffff_ffff
                )
            }
            Json => format!(
                "{{\"color\": \"{}\", \"size\": {}, \"new\": {}}}",
                rng.one(&COLORS),
                1 + rng.below(50),
                rng.below(2) == 0
            ),
        };
        Value::Text(self.cut(text, ""))
    }

    fn amount(&self, rng: &mut Rng) -> String {
        let wage = tokens(&self.name)
            .iter()
            .any(|word| WAGES.contains(&word.as_str()));
        let mut cents = match wage {
            true => (18_000 + 100 * rng.below(600)) * 100,
            // Small ones are more usual.
            false => {
                let most = 1 + rng.below(50_000);
                199 + rng.below(most)
            }
        };
        let mut decimals = 2;
        match self.kind {
            Type::Decimal(Some((digits, scale))) => {
                decimals = scale.min(2);
                if let Some(most) = 10u64.checked_pow(digits - scale + 2) {
                    cents = cents.min(most - 1);
                }
            }
            Type::Int(16) => (cents, decimals) = (cents.min(3_000_000), 0),
            Type::Int(_) => decimals = 0,
            _ => {}
        }
        match decimals {
            0 => (cents / 100).to_string(),
            1 => format!("{}.{}", cents / 100, cents % 100 / 10),
            _ => format!("{}.{:02}", cents / 100, cents % 100),
        }
    }

    fn degrees(&self, most: u64, rng: &mut Rng) -> String {
        let scale = match self.kind {
            Type::Decimal(Some((_, scale))) => scale.min(5),
            Type::Int(_) => 0,
            _ => 5,
        };
        let sign = if rng.below(2) == 0 { "-" } else { "" };
        let whole = rng.below(most);
        match scale {
            0 => format!("{sign}{whole}"),
            _ => {
                let part = rng.below(10u64.pow(scale));
                format!("{sign}{whole}.{part:0width$}", width = scale as usize)
            }
        }
    }

    /// `text` and then `end`, in the length that the column takes.
    fn cut(&self, text: String, end: &str) -> String {
        let Some(length) = self.length.filter(|_| matches!(self.kind, Type::Text(_))) else {
            return text + end;
        };
        let room = length.saturating_sub(end.len());
        let text: String = text.chars().take(room).collect();
        let text = text.trim_end();
        format!("{text}{}", &end[..end.len().min(length)])
    }

    /// The same value with a number, so that it does not repeat. None if its maker has another way.
    fn numbered(&self, value: &Value, number: u64) -> Option<Value> {
        use Maker::*;
        let Value::Text(text) = value else { return None };
        Some(Value::Text(match self.maker {
            Email => {
                let (name, domain) = text.split_once('@')?;
                // A short column keeps the number and loses part of the name.
                let end = format!("{number}@{domain}");
                self.cut(name.into(), &end)
            }
            Username | Url => self.cut(text.clone(), &number.to_string()),
            FirstName | LastName | FullName | Company | City | Address | Product | Words | Sentence => {
                self.cut(text.clone(), &format!(" {number}"))
            }
            _ => return None,
        }))
    }
}

const DAY: u64 = 24 * 60 * 60;

/// `YYYY-MM-DD` for a count of days since 1970.
fn date(days: i64) -> String {
    sqlserver::date(days + 719_162)
}

const LATER: [&str; 14] = [
    "updated",
    "modified",
    "changed",
    "end",
    "ends",
    "ended",
    "finished",
    "completed",
    "closed",
    "shipped",
    "delivered",
    "due",
    "paid",
    "expires",
];
const WAGES: [&str; 5] = ["salary", "wage", "income", "sou", "salario"];

/// `createdAt` and `created_at` as `created`, `at`.
fn tokens(name: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut lower = false;
    for c in name.chars() {
        if !c.is_alphanumeric() || c.is_uppercase() && lower {
            out.push(String::new());
        }
        lower = c.is_lowercase();
        if let Some(word) = out.last_mut().filter(|_| c.is_alphanumeric()) {
            word.extend(c.to_lowercase());
        }
    }
    out.retain(|word| !word.is_empty());
    out
}

/// What a name says about a column, in English, Catalan and Spanish.
fn guess(name: &str, table: &str, kind: Type, data_type: &str) -> Maker {
    use Maker::*;
    let words = tokens(name);
    let joined = words.concat();
    let has = |list: &str| {
        list.split(' ')
            .any(|word| words.iter().any(|w| w == word) || joined == word)
    };
    let of = |list: &str| {
        let table = tokens(table);
        list.split(' ')
            .any(|word| table.iter().any(|w| w.starts_with(word)))
    };
    match kind {
        Type::Bool => return Boolean,
        Type::Json => return Json,
        Type::Uuid => return Uuid,
        Type::Bytes => return Bytes,
        Type::Time => return Time,
        Type::Date | Type::DateTime | Type::Moment => {
            return match (
                has("birth birthday birthdate born dob naixement nacimiento"),
                kind,
            ) {
                (true, _) => BirthDate,
                (_, Type::Date) => Date,
                _ => DateTime,
            }
        }
        Type::Int(_) | Type::Decimal(_) | Type::Real | Type::Double => {
            if data_type.starts_with("year") || has("year any ano") {
                return Year;
            }
            if joined == "id" {
                return Counter;
            }
            let flag = "is has active enabled paid visible deleted public verified actiu activo pagat pagado";
            if matches!(kind, Type::Int(_)) && has(flag) {
                return Boolean;
            }
            if has("age edat edad") {
                return Age;
            }
            if has("rating score stars puntuacio") {
                return Rating;
            }
            if has("percent percentage pct discount descompte descuento") {
                return Percent;
            }
            if has("lat latitude latitud") {
                return Latitude;
            }
            if has("lon lng long longitude longitud") {
                return Longitude;
            }
            if has("quantity qty stock units count items quantitat cantidad unitats") {
                return Number;
            }
            let money = "price amount total cost salary wage income fee balance subtotal tax revenue budget import preu \
                         precio importe sou salario";
            return match has(money) || !matches!(kind, Type::Int(_)) {
                true => Amount,
                false => Number,
            };
        }
        Type::Text(_) => {}
    }
    if has("email mail correu correo") {
        Email
    } else if has("url uri website web link image avatar photo picture homepage foto imatge imagen") {
        Url
    } else if has("phone telephone mobile tel cell fax telefon telefono mobil movil") {
        Phone
    } else if has("firstname forename givenname first") {
        FirstName
    } else if has("lastname surname familyname last cognom cognoms apellido apellidos") {
        LastName
    } else if has("username login nick nickname usuari usuario") {
        Username
    } else if has("fullname author customer employee contact client manager owner") {
        FullName
    } else if has(
        "company organization organisation supplier vendor brand manufacturer empresa proveidor proveedor",
    ) {
        Company
    } else if has("city town ciutat ciudad poblacio") {
        City
    } else if has("country nation pais") {
        Country
    } else if has("address street adreca direccion carrer calle") {
        Address
    } else if has("zip zipcode postcode postal postalcode cp") {
        PostalCode
    } else if has("color colour") {
        Color
    } else if has("status state estat estado") {
        Status
    } else if has("currency moneda divisa") {
        Currency
    } else if has("uuid guid") {
        Uuid
    } else if has("json metadata") {
        Json
    } else if has("birth birthday birthdate born dob naixement nacimiento") {
        BirthDate
    } else if words.last().is_some_and(|word| word == "at") || has("datetime timestamp created updated") {
        DateTime
    } else if has("date day data fecha dia") {
        Date
    } else if has("code sku ref reference number num serial barcode isbn token codi codigo referencia") {
        Code
    } else if has(
        "description notes note comment comments body message content bio text summary descripcio \
                   descripcion comentari comentario missatge mensaje",
    ) {
        Sentence
    } else if has("name nom nombre title titol titulo label") {
        if of("customer client user people person employee contact author member patient student staff teacher usuari \
               empleat empleado")
        {
            FullName
        } else if of("compan supplier vendor brand organi empres proveidor") {
            Company
        } else if of("countr pais") {
            Country
        } else if of("cit town ciuta ciuda") {
            City
        } else {
            Product
        }
    } else if has("product item article producte producto") {
        Product
    } else {
        Words
    }
}

/// Who and where a row is about, so that its columns agree.
struct About {
    first: &'static str,
    last: &'static str,
    place: (&'static str, &'static str, &'static str),
    /// A moment of the last two years, since 1970.
    seconds: u64,
}

impl About {
    fn new(rng: &mut Rng) -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |now| now.as_secs());
        Self {
            first: rng.one(&FIRST),
            last: rng.one(&LAST),
            place: rng.one(&PLACES),
            // The ten last days are for what happens later.
            seconds: now.saturating_sub(10 * DAY + rng.below(720 * DAY)),
        }
    }
}

/// SplitMix64: enough for invented data, and it needs no dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ z >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ z >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ z >> 31
    }

    fn below(&mut self, end: u64) -> u64 {
        self.next() % end.max(1)
    }

    fn one<T: Copy, const N: usize>(&mut self, list: &[T; N]) -> T {
        list[self.below(N as u64) as usize]
    }

    fn pick<'a, T>(&mut self, list: &'a [T]) -> Option<&'a T> {
        list.get(self.below(list.len() as u64) as usize)
    }
}

/// Adds `rows` rows and returns how many the database wrote. All or none,
/// except in ClickHouse, which keeps those already sent.
pub async fn run(
    driver: &dyn DatabaseDriver,
    plan: &Plan,
    rows: u64,
    cancel: &CancellationToken,
    progress: impl Fn(u64) + Send + Sync,
) -> Result<u64, DbError> {
    let mut source = tokio::select! {
        _ = cancel.cancelled() => return Err(DbError::Cancelled),
        source = Source::read(driver, plan) => source?,
    };
    let used = |field: &&Field| field.maker != Maker::Default;
    let columns: Vec<_> = plan
        .fields
        .iter()
        .filter(used)
        .map(|field| field.name.clone())
        .collect();
    if columns.is_empty() {
        return Err(DbError::Import(
            "choose what to write in one column at least.".into(),
        ));
    }
    let (batches, receiver) = mpsc::channel(2);
    let make = async {
        let mut made = 0;
        while made < rows {
            let count = BATCH_ROWS.min(rows - made);
            let batch: Result<Vec<Row>, DbError> = (0..count).map(|_| source.row()).collect();
            let message = match batch {
                Ok(batch) => ImportBatch::Rows(batch),
                Err(error) => {
                    let _ = batches.send(ImportBatch::Failed(error)).await;
                    return;
                }
            };
            // The driver failed or was cancelled.
            if batches.send(message).await.is_err() {
                return;
            }
            made += count;
            progress(made);
        }
        let _ = batches.send(ImportBatch::Done).await;
    };
    let write = driver.import(None, &plan.table, &columns, receiver, cancel);
    tokio::join!(make, write).1
}

/// What the new rows need from the database, and the rows so far.
struct Source<'a> {
    plan: &'a Plan,
    rng: Rng,
    /// Rows to refer to, for each link.
    parents: Vec<Vec<Row>>,
    /// Values already there, for each field that repeats them.
    existing: Vec<Vec<Value>>,
    /// The highest number of each field that counts.
    highest: Vec<u64>,
    /// The fields of each unique key to check, with the values that are taken.
    taken: Vec<(Vec<usize>, HashSet<String>)>,
    made: u64,
}

impl<'a> Source<'a> {
    async fn read(driver: &dyn DatabaseDriver, plan: &'a Plan) -> Result<Self, DbError> {
        let kind = plan.kind;
        let table = plan.table.sql_name_for(kind);
        let list = |names: &[String]| -> String {
            let names: Vec<_> = names.iter().map(|name| kind.quote(name)).collect();
            names.join(", ")
        };
        let mut parents = Vec::new();
        for link in &plan.links {
            let wanted = link
                .fields
                .iter()
                .any(|&at| plan.fields[at].maker == Maker::Reference);
            let mut rows = Vec::new();
            if wanted {
                let from = link.table.sql_name_for(kind);
                let sql = format!("SELECT {} FROM {from}", list(&link.columns));
                // shortcut: only the first rows are referred to, sample them all if joins look too even.
                rows = read(driver, sql, POOL).await?;
                rows.retain(|row| !row.iter().any(Value::is_null));
                if rows.is_empty() && link.fields.iter().any(|&at| !plan.fields[at].nullable) {
                    return Err(DbError::Import(format!(
                        "{} has no rows to refer to. Fill it first.",
                        link.table.display_name()
                    )));
                }
            }
            parents.push(rows);
        }
        let (mut existing, mut highest) = (Vec::new(), Vec::new());
        for field in &plan.fields {
            let name = kind.quote(&field.name);
            let mut values = Vec::new();
            if field.maker == Maker::Existing {
                let sql = format!("SELECT {name} FROM {table} WHERE {name} IS NOT NULL");
                values = read(driver, sql, POOL).await?.into_iter().flatten().collect();
                if values.is_empty() && !field.nullable {
                    return Err(DbError::Import(format!(
                        "{} has no values yet to repeat. Choose something else for it.",
                        field.name
                    )));
                }
            }
            existing.push(values);
            let mut last = 0;
            if field.maker == Maker::Counter {
                let sql = format!("SELECT MAX({name}) FROM {table}");
                let found = read(driver, sql, 1).await?.into_iter().flatten().next();
                let found = found.and_then(|value| value.to_text().parse::<f64>().ok());
                last = found.map_or(0, |found| found.max(0.0) as u64);
            }
            highest.push(last);
        }
        let mut taken = Vec::new();
        for set in &plan.unique {
            let made_here = |&at: &usize| !matches!(plan.fields[at].maker, Maker::Default | Maker::Counter);
            // A number that goes up, or one of the database, makes the rest unique.
            if !set.iter().all(made_here) {
                continue;
            }
            let names: Vec<_> = set.iter().map(|&at| plan.fields[at].name.clone()).collect();
            let sql = format!("SELECT {} FROM {table}", list(&names));
            // shortcut: after a million rows the database finds the repeated ones, and refuses them.
            let rows = read(driver, sql, 1_000_000).await?;
            taken.push((set.clone(), rows.iter().map(|row| key(row.iter())).collect()));
        }
        let seed = SystemTime::now().duration_since(UNIX_EPOCH);
        Ok(Self {
            plan,
            rng: Rng(seed.map_or(1, |now| now.as_nanos() as u64)),
            parents,
            existing,
            highest,
            taken,
            made: 0,
        })
    }

    /// The next row, with the columns that are not left to the database.
    fn row(&mut self) -> Result<Row, DbError> {
        self.made += 1;
        let plan = self.plan;
        let about = About::new(&mut self.rng);
        let mut row: Row = (0..plan.fields.len()).map(|at| self.value(at, &about)).collect();
        for link in 0..plan.links.len() {
            self.refer(link, &mut row);
        }
        for attempt in 0.. {
            let used = |set: &[usize]| key(set.iter().map(|&at| &row[at]));
            let repeated = self.taken.iter().find(|(set, taken)| taken.contains(&used(set)));
            let Some((set, taken)) = repeated else { break };
            if attempt == TRIES {
                let names: Vec<_> = set.iter().map(|&at| plan.fields[at].name.as_str()).collect();
                return Err(DbError::Import(format!(
                    "there are not enough different values for {} after {} rows. Add fewer rows.",
                    names.join(", "),
                    self.made - 1
                )));
            }
            let (set, number) = (set.clone(), taken.len() as u64 + attempt);
            for &at in &set {
                row[at] = match plan.fields[at].numbered(&row[at], number) {
                    Some(value) => value,
                    None => self.value(at, &about),
                };
            }
            for (link, _) in plan
                .links
                .iter()
                .enumerate()
                .filter(|(_, link)| link.fields.iter().any(|at| set.contains(at)))
            {
                self.refer(link, &mut row);
            }
        }
        for (set, taken) in &mut self.taken {
            taken.insert(key(set.iter().map(|&at| &row[at])));
        }
        let mut out = Vec::with_capacity(row.len());
        for (field, value) in plan.fields.iter().zip(row) {
            if field.maker == Maker::Default {
                continue;
            }
            // They come from the database, in its own form.
            if matches!(field.maker, Maker::Existing | Maker::Reference) {
                out.push(value);
                continue;
            }
            let value = field.kind.value(plan.kind, value);
            out.push(value.map_err(|why| DbError::Import(format!("column {}: {why}.", field.name)))?);
        }
        Ok(out)
    }

    fn value(&mut self, at: usize, about: &About) -> Value {
        let field = &self.plan.fields[at];
        // Real tables have gaps.
        if field.nullable && field.maker != Maker::Reference && self.rng.below(10) == 0 {
            return Value::Null;
        }
        match field.maker {
            Maker::Existing => self.rng.pick(&self.existing[at]).cloned().unwrap_or(Value::Null),
            _ => field.make(self.highest[at] + self.made, about, &mut self.rng),
        }
    }

    /// Points a foreign key to one row of the other table.
    fn refer(&mut self, link: usize, row: &mut Row) {
        let plan = self.plan;
        let Link { fields, .. } = &plan.links[link];
        let nullable = fields.iter().all(|&at| plan.fields[at].nullable);
        let parent = match nullable && self.rng.below(10) == 0 {
            true => None,
            false => self.rng.pick(&self.parents[link]),
        };
        for (column, &at) in fields.iter().enumerate() {
            if plan.fields[at].maker == Maker::Reference {
                row[at] = parent.map_or(Value::Null, |parent| parent[column].clone());
            }
        }
    }
}

/// Many databases take `Anna` and `anna` for the same.
fn key<'a>(values: impl Iterator<Item = &'a Value>) -> String {
    let values: Vec<_> = values.map(|value| value.to_text().to_lowercase()).collect();
    values.join("\u{1f}")
}

/// The first rows of a query.
async fn read(driver: &dyn DatabaseDriver, sql: String, most: usize) -> Result<Vec<Row>, DbError> {
    let mut cursor = driver.execute(sql, QueryOptions::new(1_000));
    let mut rows = Vec::new();
    while let Some(page) = cursor.next_page().await? {
        rows.extend(page.rows);
        if rows.len() >= most {
            cursor.cancel();
            break;
        }
    }
    rows.truncate(most);
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_say_what_to_write() {
        let text = Type::Text(None);
        for (table, name, kind, expected) in [
            ("customers", "name", text, Maker::FullName),
            ("suppliers", "name", text, Maker::Company),
            ("products", "name", text, Maker::Product),
            ("x", "firstName", text, Maker::FirstName),
            ("x", "cognoms", text, Maker::LastName),
            ("x", "updated_at", text, Maker::DateTime),
            ("x", "colourful", text, Maker::Words),
            ("x", "is_paid", Type::Int(64), Maker::Boolean),
            ("x", "unit_price", Type::Decimal(None), Maker::Amount),
            ("x", "stock", Type::Int(32), Maker::Number),
            ("x", "birth_date", Type::Date, Maker::BirthDate),
            ("x", "end_date", Type::Date, Maker::Date),
        ] {
            assert_eq!(guess(name, table, kind, ""), expected, "{name}");
        }
    }

    #[test]
    fn the_values_of_an_enum_are_read_from_its_type() {
        assert_eq!(labels("enum", "enum('a','it''s, b')", &[]), ["a", "it's, b"]);
        assert_eq!(
            labels("", "Nullable(Enum8('on' = 1, 'off' = 2))", &[]),
            ["on", "off"]
        );
        let before = ["CREATE TYPE \"public\".\"mood\" AS ENUM ('sad', 'ok')".to_owned()];
        assert_eq!(labels("mood", "mood", &before), ["sad", "ok"]);
        assert_eq!(labels("text", "text", &before), [""; 0]);
    }

    #[test]
    fn values_fit_the_size_of_their_column() {
        let mut rng = Rng(1);
        for maker in Maker::ALL {
            for (kind, length) in [(Type::Text(Some(6)), 6), (Type::Decimal(Some((3, 1))), 3)] {
                let field = Field {
                    name: "salary".into(),
                    data_type: String::new(),
                    maker: *maker,
                    choices: Vec::new(),
                    refers: None,
                    kind,
                    nullable: false,
                    optional: false,
                    length: Some(length),
                    labels: vec!["a".into()],
                };
                let about = About::new(&mut rng);
                let value = field.make(1, &about, &mut rng);
                if let (Type::Text(_), Value::Text(text)) = (kind, &value) {
                    assert!(text.chars().count() <= 6, "{text}");
                    let numbered = field.numbered(&value, 123);
                    let fits = numbered.is_none_or(|value| value.to_text().chars().count() <= 6);
                    assert!(fits, "{maker} {text}");
                } else if *maker == Maker::Amount {
                    assert!(
                        value.to_text().parse::<f64>().is_ok_and(|n| n < 100.0),
                        "{value:?}"
                    );
                }
            }
        }
    }
}
