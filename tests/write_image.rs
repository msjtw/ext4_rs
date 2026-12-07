use ext4_rs::{BlockDevice, Ext4, BLOCK_SIZE};
use std::{
    fs::{File, OpenOptions},
    os::unix::fs::FileExt,
    process::Command,
    sync::Arc,
};

struct Image(File);

impl BlockDevice for Image {
    fn read_offset(&self, offset: usize) -> Vec<u8> {
        let mut bytes = vec![0; BLOCK_SIZE];
        self.0.read_exact_at(&mut bytes, offset as u64).unwrap();
        bytes
    }

    fn write_offset(&self, offset: usize, bytes: &[u8]) {
        self.0.write_all_at(bytes, offset as u64).unwrap();
    }
}

#[test]
fn create_overwrite_and_reopen() {
    let path = std::env::temp_dir().join(format!("ext4-write-{}.img", std::process::id()));
    let file = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    file.set_len(32 << 20).unwrap();
    assert!(Command::new("mkfs.ext4")
        .args([
            "-q",
            "-F",
            "-b",
            "4096",
            "-I",
            "256",
            "-O",
            "none,extent,filetype,sparse_super,large_file,64bit",
            "-E",
            "lazy_itable_init=0"
        ])
        .arg(&path)
        .status()
        .unwrap()
        .success());
    let device = Arc::new(Image(file));
    let fs = Ext4::open(device.clone());
    let inode = fs.create(2, "created", 0o100644).unwrap().inode_num;
    let mut expected = vec![0x51; 3 * BLOCK_SIZE + 1];
    assert_eq!(fs.write_at(inode, 0, &expected).unwrap(), expected.len());
    assert_eq!(fs.write_at(inode, 7, b"xyz").unwrap(), 3);
    expected[7..10].copy_from_slice(b"xyz");
    drop(fs);
    device.0.sync_all().unwrap();
    let fs = Ext4::open(device);
    let mut actual = vec![0; expected.len() + 1];
    assert_eq!(fs.read_at(inode, 0, &mut actual).unwrap(), expected.len());
    assert_eq!(&actual[..expected.len()], expected);
    drop(fs);
    assert!(
        Command::new("e2fsck")
            .arg("-fn")
            .arg(&path)
            .status()
            .unwrap()
            .success(),
        "{}",
        path.display()
    );
    std::fs::remove_file(path).unwrap();
}
