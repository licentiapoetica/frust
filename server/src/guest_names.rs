//! Names for guests (Site settings → "Names for guests", `guest_posting.names`): two words made from
//! the address, "GuardedSpirit", the same for every post from there. Recognising, not proving: two
//! addresses can share a name, and whoever gets another address has another name.
//!
//! The name is stored with the post (`comments.guest_name`, `items.chat_name`), so it stays when the
//! word lists, the secret or the setting change.

use crate::config::Config;

/// The name of an address. Made with the secret of the stored IP hashes, so nobody else can tell
/// which address a name could be. An IPv6 /64 is one visitor, as for the limits.
pub fn of(cfg: &Config, ip: &str) -> String {
    pick(&crate::security::hash_ip(cfg, &format!("guest name:{}", crate::security::rate_key(ip))))
}

fn pick(hex: &str) -> String {
    let word = |list: &[&'static str], part: &str| list[(u32::from_str_radix(part, 16).unwrap_or(0) as usize) % list.len()];
    format!("{}{}", word(FIRST, &hex[..8]), word(SECOND, &hex[8..16]))
}

#[rustfmt::skip]
const FIRST: &[&str] = &[
    "Amber", "Ancient", "Arctic", "Ardent", "Ashen", "Astral", "Atomic", "August", "Autumn", "Azure", "Balanced", "Bashful", "Blazing", "Blessed",
    "Blissful", "Bold", "Bouncing", "Brave", "Breezy", "Bright", "Brisk", "Bronze", "Bubbly", "Burning", "Calm", "Candid", "Careful", "Cautious",
    "Celestial", "Charmed", "Cheerful", "Chosen", "Chrome", "Clever", "Cloudy", "Cobalt", "Colossal", "Copper", "Coral", "Cosmic", "Cosy", "Crimson",
    "Crispy", "Cryptic", "Crystal", "Curious", "Cyber", "Dancing", "Dapper", "Daring", "Dashing", "Dawning", "Dazzling", "Deep", "Defiant", "Digital",
    "Distant", "Divine", "Dreaming", "Drifting", "Drowsy", "Dusty", "Eager", "Early", "Earnest", "Echoing", "Electric", "Elegant", "Elusive",
    "Emerald", "Enchanted", "Endless", "Epic", "Eternal", "Evening", "Fabled", "Faithful", "Famous", "Fancy", "Fearless", "Feral", "Festive", "Fiery",
    "Fleeting", "Floating", "Fluffy", "Flying", "Foggy", "Forgotten", "Fortunate", "Fragrant", "Free", "Fresh", "Friendly", "Frosty", "Frozen",
    "Gallant", "Gentle", "Ghostly", "Giant", "Gifted", "Gilded", "Glacial", "Gleaming", "Gliding", "Glowing", "Golden", "Graceful", "Grand",
    "Granite", "Grateful", "Groovy", "Guarded", "Guiding", "Happy", "Hasty", "Haunted", "Hazy", "Hidden", "Hollow", "Honest", "Hopeful", "Humble",
    "Humming", "Hushed", "Icy", "Immortal", "Indigo", "Infinite", "Inner", "Iron", "Ivory", "Jade", "Jolly", "Jovial", "Joyful", "Keen", "Kind",
    "Lasting", "Laughing", "Lavender", "Leaping", "Legendary", "Lively", "Lone", "Loud", "Loyal", "Lucid", "Lucky", "Luminous", "Lunar", "Lush",
    "Magic", "Magnetic", "Majestic", "Marble", "Marching", "Mellow", "Merry", "Midnight", "Mighty", "Mild", "Mindful", "Mirrored", "Misty", "Modest",
    "Moonlit", "Mossy", "Musical", "Mystic", "Nameless", "Neon", "Nimble", "Noble", "Nocturnal", "Northern", "Obsidian", "Odd", "Olive", "Opal",
    "Orbital", "Outer", "Painted", "Pale", "Patient", "Peaceful", "Pearly", "Phantom", "Placid", "Playful", "Plucky", "Polar", "Polite", "Prancing",
    "Primal", "Prismatic", "Proud", "Purple", "Quaint", "Quick", "Quiet", "Radiant", "Rainy", "Rapid", "Rare", "Rebel", "Regal", "Restless",
    "Roaming", "Rocky", "Royal", "Ruby", "Rugged", "Runic", "Rustic", "Sacred", "Salty", "Sapphire", "Scarlet", "Secret", "Serene", "Shaded",
    "Shadow", "Shimmering", "Shining", "Shy", "Silent", "Silken", "Silver", "Sincere", "Singing", "Sleepy", "Smiling", "Smoky", "Snowy", "Solar",
    "Solemn", "Solid", "Sonic", "Southern", "Sparkling", "Spectral", "Spirited", "Starry", "Steady", "Stellar", "Stoic", "Stormy", "Sturdy",
    "Sublime", "Sunny", "Swift", "Tender", "Thunder", "Tidal", "Timeless", "Tiny", "Topaz", "Tranquil", "Trusty", "Turbo", "Twilight", "Twinkling",
    "Undying", "Upbeat", "Valiant", "Vast", "Velvet", "Verdant", "Vibrant", "Vigilant", "Violet", "Vivid", "Wandering", "Warm", "Watchful", "Western",
    "Whirling", "Whispering", "Wild", "Winged", "Winter", "Wise", "Witty", "Woven", "Young", "Zealous", "Zesty",
];

#[rustfmt::skip]
const SECOND: &[&str] = &[
    "Acorn", "Albatross", "Anchor", "Antler", "Arrow", "Aspen", "Atlas", "Aurora", "Avalanche", "Badger", "Ballad", "Bamboo", "Banner", "Basilisk",
    "Beacon", "Bear", "Beetle", "Bell", "Birch", "Bison", "Blizzard", "Blossom", "Bobcat", "Boulder", "Breeze", "Bridge", "Brook", "Buffalo",
    "Butterfly", "Cactus", "Canyon", "Caravan", "Cardinal", "Castle", "Cat", "Cavern", "Cedar", "Centaur", "Chameleon", "Cheetah", "Cipher",
    "Circuit", "Cliff", "Cloud", "Clover", "Comet", "Compass", "Condor", "Cosmos", "Cougar", "Coyote", "Crane", "Crater", "Cricket", "Crow", "Crown",
    "Crystal", "Cyclone", "Dagger", "Daisy", "Dawn", "Deer", "Desert", "Dolphin", "Dragon", "Dragonfly", "Dream", "Drifter", "Drum", "Dune", "Dusk",
    "Eagle", "Echo", "Eclipse", "Elk", "Ember", "Falcon", "Feather", "Fern", "Ferret", "Finch", "Firefly", "Flame", "Flute", "Forest", "Fortress",
    "Fountain", "Fox", "Galaxy", "Garden", "Gargoyle", "Gazelle", "Gecko", "Geyser", "Ghost", "Giraffe", "Glacier", "Golem", "Goose", "Griffin",
    "Grove", "Guardian", "Hammer", "Harbor", "Hare", "Harp", "Hawk", "Hedgehog", "Helmet", "Heron", "Hill", "Horizon", "Hornet", "Hound", "Hydra",
    "Ibis", "Iguana", "Island", "Jackal", "Jaguar", "Jay", "Jellyfish", "Journey", "Juniper", "Kestrel", "Key", "Kite", "Knight", "Koala", "Kraken",
    "Lagoon", "Lake", "Lantern", "Lark", "Leopard", "Lighthouse", "Lily", "Lion", "Lizard", "Lotus", "Lynx", "Magpie", "Mammoth", "Mantis", "Maple",
    "Marmot", "Meadow", "Melody", "Mermaid", "Meteor", "Mirage", "Mirror", "Monolith", "Moon", "Moose", "Moth", "Mountain", "Mushroom", "Narwhal",
    "Nebula", "Nightingale", "Nomad", "Nova", "Oak", "Oasis", "Ocean", "Ocelot", "Octopus", "Oracle", "Orca", "Orchid", "Oriole", "Osprey", "Otter",
    "Owl", "Panda", "Panther", "Parrot", "Pebble", "Pegasus", "Pelican", "Penguin", "Phoenix", "Pine", "Pioneer", "Planet", "Poet", "Prairie",
    "Prism", "Puffin", "Puma", "Pyramid", "Quartz", "Quasar", "Quill", "Rabbit", "Raccoon", "Rain", "Ranger", "Raven", "Reef", "Ridge", "River",
    "Robin", "Rocket", "Rose", "Sailor", "Salamander", "Satellite", "Scarab", "Scholar", "Seahorse", "Seal", "Sentinel", "Shadow", "Shark", "Shield",
    "Shore", "Signal", "Sky", "Snowflake", "Sparrow", "Sphinx", "Spirit", "Spruce", "Squirrel", "Star", "Stone", "Stork", "Storm", "Stream", "Summit",
    "Sun", "Sundial", "Swallow", "Swan", "Sword", "Temple", "Thistle", "Tiger", "Titan", "Toucan", "Tower", "Traveler", "Tulip", "Tundra", "Turtle",
    "Unicorn", "Valley", "Viper", "Voyager", "Walrus", "Wanderer", "Waterfall", "Wave", "Whale", "Willow", "Wind", "Wizard", "Wolf", "Wolverine",
    "Wombat", "Wren", "Wyvern", "Yak", "Yeti", "Zebra", "Zephyr",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_two_words_per_address() {
        let cfg = crate::media::test_cfg("main: { invite_secret: test }");
        let a = of(&cfg, "198.51.100.7");
        assert_eq!(a, of(&cfg, "198.51.100.7"));
        assert_eq!(a.chars().filter(char::is_ascii_uppercase).count(), 2, "{a}");
        assert_eq!(of(&cfg, "2001:db8:1:2:aaaa::1"), of(&cfg, "2001:db8:1:2:bbbb::9"));
        let many: std::collections::HashSet<String> = (0..200).map(|i| of(&cfg, &format!("198.51.100.{i}"))).collect();
        assert!(many.len() > 190, "{}", many.len());
        let other = crate::media::test_cfg("main: { invite_secret: other }");
        assert_ne!(a, of(&other, "198.51.100.7"));
        for list in [FIRST, SECOND] {
            assert!(list.len() >= 250 && list.windows(2).all(|w| w[0] < w[1]));
            assert!(list.iter().all(|w| w.len() <= 20 && w.bytes().skip(1).all(|b| b.is_ascii_lowercase())));
        }
    }
}
