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
    fs.truncate_inode(&mut fs.get_inode_ref(inode), 13).unwrap();
    expected.truncate(13);
    expected.resize(2 * BLOCK_SIZE + 9, 0);
    assert_eq!(fs.write_at(inode, expected.len(), b"end").unwrap(), 3);
    expected.extend_from_slice(b"end");
    assert!(fs.write_at(inode, usize::MAX, b"!").is_err());
    let filler = fs.create(2, "filler", 0o100600).unwrap().inode_num;
    let payload = vec![0x5a; 32 << 20];
    let copied = fs.write_at(filler, 0, &payload).unwrap();
    assert!(copied > 0 && copied < payload.len());
    assert_eq!(fs.get_inode_ref(filler).inode.size(), copied as u64);
    assert_eq!(fs.write_at(filler, copied, b"!").unwrap_err().error(), ext4_rs::Errno::ENOSPC);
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
