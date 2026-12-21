//! Tries what a tool may and may not do. The input is a command and its
//! arguments, separated by spaces; an unknown command is an error.

use std::collections::{hash_map::DefaultHasher, HashMap};
use std::fmt::Display;
use std::fs;
use std::hash::{BuildHasher, BuildHasherDefault};
use std::hint::black_box;

use wasip2::filesystem::types::{Descriptor, DescriptorFlags, OpenFlags, PathFlags};

wit_bindgen::generate!({ path: "../wit", world: "tool" });

struct Tool;

type FixedMap<K, V> = HashMap<K, V, BuildHasherDefault<DefaultHasher>>;

impl Guest for Tool {
    fn run(input: String) -> Result<String, String> {
        let mut words = input.split(' ');
        let command = words.next().unwrap_or_default();
        let args: Vec<&str> = words.collect();
        match (command, args.as_slice()) {
            ("echo", args) => Ok(args.join(" ")),
            ("fail", args) => Err(args.join(" ")),
            ("panic", _) => panic!("the probe panics"),
            ("exit", _) => std::process::exit(3),
            ("print", _) => {
                println!("to stdout");
                eprintln!("to stderr");
                Ok("printed".into())
            }
            ("host", _) => {
                let mut line = String::new();
                let read = std::io::stdin().read_line(&mut line).map_err(text)?;
                let (args, vars) = (std::env::args().count(), std::env::vars().count());
                Ok(format!("args {args}, vars {vars}, stdin {read}"))
            }

            ("read", [path]) => fs::read_to_string(path).map_err(text),
            ("write", [path]) => fs::write(path, "x").map_err(text).map(done),
            ("append", [path]) => fs::OpenOptions::new()
                .append(true)
                .open(path)
                .map_err(text)
                .map(done),
            ("mkdir", [path]) => fs::create_dir(path).map_err(text).map(done),
            ("rmdir", [path]) => fs::remove_dir(path).map_err(text).map(done),
            ("remove", [path]) => fs::remove_file(path).map_err(text).map(done),
            ("rename", [from, to]) => fs::rename(from, to).map_err(text).map(done),
            ("link", [from, to]) => fs::hard_link(from, to).map_err(text).map(done),
            ("symlink", [target, link]) => {
                let (dir, _) = preopen(0)?;
                dir.symlink_at(target, link).map_err(text).map(done)
            }
            ("touch", [path]) => fs::File::open(path)
                .and_then(|file| file.set_modified(std::time::UNIX_EPOCH))
                .map_err(text)
                .map(done),

            ("list", [path]) => {
                let mut names = Vec::new();
                for entry in fs::read_dir(path).map_err(text)? {
                    let entry = entry.map_err(text)?;
                    names.push(entry.file_name().to_string_lossy().into_owned());
                }
                Ok(names.join(" "))
            }
            // Of the first granted folder, or a path in it: what WASI says.
            ("stat", args) => {
                let (dir, _) = preopen(0)?;
                let own = dir.stat().map_err(text)?;
                let stat = match args {
                    [path] => dir.stat_at(PathFlags::empty(), path).map_err(text)?,
                    _ => own,
                };
                Ok(format!(
                    "links {} size {} times {}",
                    stat.link_count,
                    stat.size,
                    [
                        stat.data_access_timestamp,
                        stat.data_modification_timestamp,
                        stat.status_change_timestamp,
                    ]
                    .iter()
                    .flatten()
                    .count()
                ))
            }
            // The metadata hash of each path, by path and then by descriptor.
            ("identity", paths) => {
                let (dir, _) = preopen(0)?;
                let mut out = Vec::new();
                for path in paths {
                    let hash = dir.metadata_hash_at(PathFlags::empty(), path);
                    let hash = hash.map_err(text)?;
                    let flags = (OpenFlags::empty(), DescriptorFlags::READ);
                    let file = dir
                        .open_at(PathFlags::empty(), path, flags.0, flags.1)
                        .map_err(text)?;
                    let same = file.metadata_hash().map_err(text)?;
                    out.push(format!("{}:{}", hash.lower, same.lower));
                    if (hash.upper, same.upper) != (0, 0) {
                        return Err("the upper half is not 0".into());
                    }
                }
                Ok(out.join(" "))
            }

            ("clock", _) => Ok(format!("{:?}", std::time::SystemTime::now())),
            ("instant", _) => Ok(format!("{:?}", std::time::Instant::now())),
            ("sleep", _) => {
                std::thread::sleep(std::time::Duration::from_millis(1));
                Ok(done(()))
            }
            ("random", _) => {
                let bytes = wasip2::random::random::get_random_bytes(8);
                Ok(format!("{bytes:?}"))
            }
            ("socket", _) => {
                let stream = std::net::TcpStream::connect("127.0.0.1:9");
                stream.map_err(text).map(|_| done(()))
            }
            ("resolve", _) => {
                use std::net::ToSocketAddrs;
                let found = "localhost:80".to_socket_addrs().map_err(text)?;
                Ok(found.count().to_string())
            }

            // The number of distinct words, with Rust's default map and with
            // the one the README recommends.
            ("default-map", words) => Ok(distinct::<std::hash::RandomState>(words)),
            ("fixed-map", words) => Ok(distinct::<BuildHasherDefault<DefaultHasher>>(words)),

            ("loop", _) => {
                let mut n: u64 = 0;
                loop {
                    n = black_box(n.wrapping_add(1));
                }
            }
            // Fills this many MiB and holds them all.
            ("grow", [mib]) => {
                let mib: usize = mib.parse().map_err(text)?;
                let mut held = Vec::new();
                for _ in 0..mib {
                    held.push(black_box(vec![1_u8; 1 << 20]));
                }
                Ok(held.len().to_string())
            }
            _ => Err(format!("unknown command `{input}`")),
        }
    }
}

fn distinct<S: BuildHasher + Default>(words: &[&str]) -> String {
    let mut counts: HashMap<&str, u64, S> = HashMap::default();
    for word in words {
        *counts.entry(word).or_insert(0) += 1;
    }
    counts.len().to_string()
}

/// Keeps the README's type alias compiled as it is written there.
const _: fn() -> FixedMap<u8, u8> = FixedMap::default;

fn preopen(index: usize) -> Result<(Descriptor, String), String> {
    let mut all = wasip2::filesystem::preopens::get_directories();
    if index < all.len() {
        Ok(all.swap_remove(index))
    } else {
        Err("no folder is granted".into())
    }
}

fn text(error: impl Display) -> String {
    error.to_string()
}

fn done<T>(_: T) -> String {
    "done".into()
}

export!(Tool);
