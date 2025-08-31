use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use thiserror::Error;

// ZIP关键签名常量
const EOCD_SIG: u32 = 0x06054b50;
const ZIP64_LOCATOR_SIG: u32 = 0x07064b50;
const ZIP64_EOCD_SIG: u32 = 0x06064b50;
const CENTRAL_DIR_SIG: u32 = 0x02014b50;
const ZIP64_EXT_TAG: u16 = 0x0001;
const CENTRAL_DIR_FIXED_SIZE: u64 = 46;

// 简化错误类型
#[derive(Error, Debug)]
enum ZipFixError {
    #[error("IO错误: {0}")]
    Io(#[from] std::io::Error),
    #[error("找不到ZIP尾部结构")]
    EocdNotFound,
    #[error("ZIP格式错误")]
    BadZip,
}
type Result<T> = std::result::Result<T, ZipFixError>;

// 辅助读取函数（简化，不额外校验）
fn read_u16(f: &mut File) -> Result<u16> {
    let mut b = [0; 2];
    f.read_exact(&mut b)?;
    Ok(u16::from_le_bytes(b))
}
fn read_u32(f: &mut File) -> Result<u32> {
    let mut b = [0; 4];
    f.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}
fn read_u64(f: &mut File) -> Result<u64> {
    let mut b = [0; 8];
    f.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

// 主函数：命令行参数处理 + 核心修复
fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 2 {
        eprintln!("用法: {} <待修复ZIP文件>", args[0]);
        std::process::exit(1);
    }
    let path = &args[1];
    if !Path::new(path).exists() {
        eprintln!("文件不存在: {}", path);
        std::process::exit(1);
    }

    // 打开文件并执行修复（加缓冲提升效率，可选但推荐）
    let mut f = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)?;
    fix_zip_offsets(&mut f)?;
    println!("修复完成！文件: {}", path);
    Ok(())
}

// 核心：修复ZIP偏移量（模拟zip -A）
fn fix_zip_offsets(f: &mut File) -> Result<()> {
    let file_size = f.metadata()?.len();
    // 1. 找尾部结构（EOCD或Zip64定位器）
    let (is_zip64, tail_pos) = find_tail_struct(f, file_size)?;
    
    // 2. 按格式修复
    if is_zip64 {
        fix_zip64(f, tail_pos)?;
    } else {
        fix_regular(f, tail_pos)?;
    }
    Ok(())
}

// 找ZIP尾部结构（简化搜索逻辑，确保不越界）
fn find_tail_struct(f: &mut File, file_size: u64) -> Result<(bool, u64)> {
    let search_range = 0x10000; // 64KB搜索范围，覆盖最大注释长度
    let search_start = if file_size > search_range {
        file_size - search_range
    } else {
        0
    };
    let buf_len = (file_size - search_start) as usize;
    let mut buf = vec![0; buf_len];
    f.seek(SeekFrom::Start(search_start))?;
    f.read_exact(&mut buf)?;

    // 反向找签名（从后往前，优先Zip64定位器）
    for i in (0..buf_len - 3).rev() {
        let sig = u32::from_le_bytes([buf[i], buf[i+1], buf[i+2], buf[i+3]]);
        if sig == ZIP64_LOCATOR_SIG {
            return Ok((true, search_start + i as u64));
        } else if sig == EOCD_SIG {
            return Ok((false, search_start + i as u64));
        }
    }
    Err(ZipFixError::EocdNotFound)
}

// 修复普通ZIP（32位偏移，确保字段位置准确）
fn fix_regular(f: &mut File, eocd_pos: u64) -> Result<()> {
    // 读取EOCD关键字段（严格按偏移顺序）
    f.seek(SeekFrom::Start(eocd_pos))?;
    let _sig = read_u32(f)?; // 跳过签名（已验证）
    let _disk_num = read_u16(f)?; // 磁盘号（无用）
    let _cd_disk = read_u16(f)?; // 中央目录所在磁盘（无用）
    let _disk_ent = read_u16(f)?; // 当前磁盘条目数（无用）
    let total_ent = read_u16(f)?; // 总条目数（关键）
    let cd_size = read_u32(f)?; // 中央目录大小（关键）
    let old_cd_offset = read_u32(f)?; // 原始中央目录偏移（关键）
    let _comment_len = read_u16(f)?; // 注释长度（无用）

    // 计算前置数据长度 + 中央目录实际起始位置（避免负数）
    let cd_actual_start = eocd_pos - cd_size as u64;
    let prefix_len = cd_actual_start.saturating_sub(old_cd_offset as u64);
    if prefix_len <= 0 {
        println!("未检测到前置数据，无需修复");
        return Ok(());
    }

    // 修复中央目录所有条目的本地头偏移
    fix_central_dir(f, cd_actual_start, total_ent as u64, prefix_len, false)?;

    // 修复EOCD中的中央目录偏移（字段位置：EOCD起始+16字节）
    f.seek(SeekFrom::Start(eocd_pos + 16))?;
    f.write_all(&cd_actual_start.to_le_bytes())?;
    Ok(())
}

// 修复Zip64（64位偏移，处理扩展字段）
fn fix_zip64(f: &mut File, locator_pos: u64) -> Result<()> {
    // 1. 读取Zip64定位器（找Zip64 EOCD位置）
    f.seek(SeekFrom::Start(locator_pos))?;
    let _sig = read_u32(f)?; // 签名已验证
    let _disk_num = read_u32(f)?; // 无用
    let eocd_pos = read_u64(f)?; // Zip64 EOCD偏移（关键）
    let _total_disks = read_u32(f)?; // 无用

    // 2. 读取Zip64 EOCD关键字段
    f.seek(SeekFrom::Start(eocd_pos))?;
    let _sig = read_u32(f)?; // 签名已验证
    let _size = read_u64(f)?; // 记录大小（无用）
    let _ver_made = read_u16(f)?; // 创建版本（无用）
    let _ver_need = read_u16(f)?; // 所需版本（无用）
    let _disk_num = read_u32(f)?; // 无用
    let _cd_disk = read_u32(f)?; // 无用
    let _disk_ent = read_u64(f)?; // 无用
    let total_ent = read_u64(f)?; // 总条目数（关键）
    let cd_size = read_u64(f)?; // 中央目录大小（关键）
    let old_cd_offset = read_u64(f)?; // 原始中央目录偏移（关键）

    // 计算前置数据长度 + 中央目录实际起始位置
    let cd_actual_start = eocd_pos - cd_size;
    let prefix_len = cd_actual_start.saturating_sub(old_cd_offset);
    if prefix_len <= 0 {
        println!("未检测到前置数据，无需修复");
        return Ok(());
    }

    // 3. 修复中央目录条目（含Zip64扩展字段）
    fix_central_dir(f, cd_actual_start, total_ent, prefix_len, true)?;

    // 4. 修复Zip64 EOCD的中央目录偏移（字段位置：EOCD起始+48字节）
    f.seek(SeekFrom::Start(eocd_pos + 48))?;
    f.write_all(&cd_actual_start.to_le_bytes())?;

    // 5. 修复Zip64定位器的EOCD偏移（字段位置：定位器起始+8字节）
    let new_eocd_offset = eocd_pos + prefix_len;
    f.seek(SeekFrom::Start(locator_pos + 8))?;
    f.write_all(&new_eocd_offset.to_le_bytes())?;
    Ok(())
}

// 修复中央目录条目（通用逻辑，支持普通/Zip64，解决类型转换问题）
fn fix_central_dir(
    f: &mut File,
    cd_start: u64,
    entry_count: u64,
    prefix_len: u64,
    is_zip64: bool,
) -> Result<()> {
    let mut curr_pos = cd_start;
    for entry_idx in 0..entry_count {
        // 验证条目签名（确保是中央目录条目）
        f.seek(SeekFrom::Start(curr_pos))?;
        if read_u32(f)? != CENTRAL_DIR_SIG {
            return Err(ZipFixError::BadZip);
        }

        // 修复32位本地头偏移（字段位置：条目起始+42字节）
        let local_off_pos = curr_pos + 42;
        f.seek(SeekFrom::Start(local_off_pos))?;
        let old_off = read_u32(f)?;
        let new_off = (old_off as u64 + prefix_len) as u32;
        f.seek(SeekFrom::Start(local_off_pos))?;
        f.write_all(&new_off.to_le_bytes())?;

        // 若为Zip64，修复扩展字段中的64位本地头偏移
        if is_zip64 {
            // 读取文件名长度和扩展字段长度（字段位置：条目起始+28字节）
            f.seek(SeekFrom::Start(curr_pos + 28))?;
            let fname_len = read_u16(f)? as u64;
            let extra_len = read_u16(f)? as u64;
            let extra_pos = curr_pos + CENTRAL_DIR_FIXED_SIZE + fname_len;

            if extra_len > 0 {
                // 读取扩展字段数据
                f.seek(SeekFrom::Start(extra_pos))?;
                let mut extra_buf = vec![0; extra_len as usize];
                f.read_exact(&mut extra_buf)?;

                // 解析扩展字段（找Zip64标签0x0001）
                let mut idx = 0;
                while idx + 4 <= extra_buf.len() {
                    let tag = u16::from_le_bytes([extra_buf[idx], extra_buf[idx + 1]]);
                    let field_size = u16::from_le_bytes([extra_buf[idx + 2], extra_buf[idx + 3]]) as usize;
                    idx += 4;

                    // 仅处理Zip64扩展字段
                    if tag == ZIP64_EXT_TAG && idx + field_size <= extra_buf.len() {
                        // 64位本地头偏移在扩展字段中的位置：字段起始+16字节
                        let zip64_off_offset = 16;
                        if field_size >= zip64_off_offset + 8 {
                            // 读取原始64位偏移，修正后写回
                            let old_off64 = u64::from_le_bytes(
                                extra_buf[idx + zip64_off_offset..idx + zip64_off_offset + 8]
                                    .try_into()
                                    .unwrap()
                            );
                            let new_off64 = old_off64 + prefix_len;

                            // 关键修复：将usize索引转为u64偏移量（解决类型不匹配）
                            let write_pos = extra_pos + idx as u64 + zip64_off_offset as u64;
                            f.seek(SeekFrom::Start(write_pos))?;
                            f.write_all(&new_off64.to_le_bytes())?;
                        }
                        idx += field_size;
                    } else {
                        // 跳过其他扩展字段
                        idx += field_size;
                    }
                }
            }
        }

        // 计算下一个条目的位置（避免越界）
        f.seek(SeekFrom::Start(curr_pos + 28))?;
        let fname_len = read_u16(f)? as u64;
        let extra_len = read_u16(f)? as u64;
        curr_pos += CENTRAL_DIR_FIXED_SIZE + fname_len + extra_len;

        // 防呆：若条目位置超出文件范围，终止修复（避免无限循环）
        if curr_pos > f.metadata()?.len() {
            return Err(ZipFixError::BadZip);
        }
    }
    Ok(())
}
