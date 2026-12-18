//! How disks, partitions, operations and refusals are worded, in both languages.

use rpm_core::model::*;
use rpm_core::ops::{Op, OpError};

/// Left-to-right run inside Arabic text (Unicode isolate), so "C:" or "NTFS" keep their order.
pub fn ltr(s: &str) -> String {
    format!("\u{2066}{s}\u{2069}")
}

/// A name that may be Arabic or Latin (a volume label, a disk model): it takes its own direction.
pub fn fsi(s: &str) -> String {
    format!("\u{2068}{s}\u{2069}")
}

pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["بايت", "كيلوبايت", "ميغابايت", "غيغابايت", "تيرابايت"];
    const UNITS_EN: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    let units = if crate::lang::en() { UNITS_EN } else { UNITS };
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 || v >= 100.0 { format!("{v:.0} {}", units[i]) } else { format!("{v:.1} {}", units[i]) }
}

/// Short size for the disk map, always with Latin units (it sits in a narrow segment).
pub fn size_short(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 || v >= 100.0 { format!("{v:.0} {}", UNITS[i]) } else { format!("{v:.1} {}", UNITS[i]) }
}

pub fn ops_count(n: usize) -> String {
    crate::lang::count(n, ["عملية واحدة", "عمليتان", "عمليات", "عملية"], ["operation", "operations"])
}

/// The last part of a path, for titles.
pub fn file_name(path: &str) -> &str {
    path.rsplit('\\').next().unwrap_or(path)
}

pub fn parts_count(n: usize) -> String {
    crate::lang::count(n, ["قسم واحد", "قسمان", "أقسام", "قسمًا"], ["partition", "partitions"])
}

pub fn disks_count(n: usize) -> String {
    crate::lang::count(n, ["قرص واحد", "قرصان", "أقراص", "قرصًا"], ["disk", "disks"])
}

pub fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::Efi => l!("قسم إقلاع EFI", "EFI system partition"),
        Kind::Msr => l!("قسم Microsoft المحجوز", "Microsoft reserved partition"),
        Kind::Recovery => l!("قسم الاسترداد", "Recovery partition"),
        Kind::Basic => l!("قسم بيانات", "Data partition"),
        Kind::Linux => l!("قسم Linux", "Linux partition"),
        Kind::LinuxSwap => l!("قسم تبديل Linux", "Linux swap"),
        Kind::Extended => l!("قسم ممتد", "Extended partition"),
        Kind::Ldm => l!("قسم قرص ديناميكي", "Dynamic disk partition"),
        Kind::Other => l!("قسم غير معروف", "Unknown partition"),
    }
}

pub fn bus_name(b: Bus) -> &'static str {
    match b {
        Bus::Nvme => "NVMe",
        Bus::Sata => "SATA",
        Bus::Usb => "USB",
        Bus::Sas => "SAS",
        Bus::Scsi => "SCSI",
        Bus::Raid => "RAID",
        Bus::Virtual => l!("افتراضي", "Virtual"),
        Bus::Sd => l!("بطاقة SD", "SD card"),
        Bus::Other => l!("أخرى", "Other"),
    }
}

pub fn style_name(s: Style) -> &'static str {
    match s {
        Style::Gpt => "GPT",
        Style::Mbr => "MBR",
        Style::Raw => l!("غير مهيأ", "Not initialized"),
    }
}

/// "C: Windows", "D: نسخ احتياطي", "قسم الاسترداد" — what the user calls a partition.
pub fn part_name(p: &Partition) -> String {
    let label = p.volume.as_ref().map(|v| v.label.trim().to_string()).unwrap_or_default();
    let letter = p.letter().map(|l| ltr(&format!("{l}:")));
    match (letter, label.is_empty()) {
        (Some(l), false) => format!("{l} {}", fsi(&label)),
        (Some(l), true) => {
            if p.is_windows() {
                format!("{l} Windows")
            } else {
                format!("{l} {}", l!("قرص محلي", "Local disk"))
            }
        }
        (None, false) if p.kind == Kind::Basic => fsi(&label),
        _ => kind_name(p.kind).to_string(),
    }
}

pub fn disk_title(d: &Disk) -> String {
    let model = if d.model.is_empty() { l!("قرص", "Disk").to_string() } else { fsi(&d.model) };
    lf!("القرص {} · {}", "Disk {} · {}", d.number, model)
}

pub fn op_title(disks: &[Disk], op: &Op) -> String {
    let name = |disk: u32, offset: u64| {
        disks
            .iter()
            .find(|d| d.number == disk)
            .and_then(|d| d.by_offset(offset))
            .map(part_name)
            .unwrap_or_else(|| l!("قسم", "a partition").to_string())
    };
    match op {
        Op::Initialize { disk } => lf!("تهيئة القرص {} بجدول GPT", "Initialize disk {} as GPT", disk),
        Op::ConvertStyle { disk, style } => lf!("تحويل القرص {} إلى {}", "Convert disk {} to {}", disk, ltr(style_name(*style))),
        Op::Create { size: s, fs, letter, label, .. } => {
            let mut t = lf!("إنشاء قسم {} بنظام {}", "Create a {} {} partition", size(*s), ltr(fs.ps_name()));
            if let Some(l) = letter {
                t.push_str(&lf!(" بالحرف {}", " as {}", ltr(&format!("{l}:"))));
            }
            if !label.is_empty() {
                t.push_str(&lf!(" باسم «{}»", " named “{}”", fsi(label)));
            }
            t
        }
        Op::Delete { at } => lf!("حذف {}", "Delete {}", name(at.disk, at.offset)),
        Op::Format { at, fs, full: false, .. } => lf!("تنسيق {} بنظام {}", "Format {} as {}", name(at.disk, at.offset), ltr(fs.ps_name())),
        Op::Format { at, fs, full: true, .. } => {
            lf!("تنسيق {} بنظام {} مع مسح كامل", "Format {} as {} and erase every sector", name(at.disk, at.offset), ltr(fs.ps_name()))
        }
        Op::Resize { at, new_size } => {
            if *new_size < at.size {
                lf!("تقليص {} من {} إلى {}", "Shrink {} from {} to {}", name(at.disk, at.offset), size(at.size), size(*new_size))
            } else {
                lf!("توسيع {} من {} إلى {}", "Extend {} from {} to {}", name(at.disk, at.offset), size(at.size), size(*new_size))
            }
        }
        Op::SetLetter { at, letter: Some(l) } => lf!("إعطاء {} الحرف {}", "Give {} the letter {}", name(at.disk, at.offset), ltr(&format!("{l}:"))),
        Op::SetLetter { at, letter: None } => lf!("إزالة حرف {}", "Remove the letter of {}", name(at.disk, at.offset)),
        Op::SetLabel { at, label } if label.is_empty() => lf!("إزالة اسم {}", "Clear the name of {}", name(at.disk, at.offset)),
        Op::SetLabel { at, label } => lf!("تسمية {} باسم «{}»", "Rename {} to “{}”", name(at.disk, at.offset), fsi(label)),
        Op::ConvertNtfs { at } => lf!("تحويل {} من FAT32 إلى NTFS", "Convert {} from FAT32 to NTFS", name(at.disk, at.offset)),
        Op::Check { at } => lf!("فحص {} وإصلاح أخطائه", "Check {} and repair errors", name(at.disk, at.offset)),
        Op::WipeFree { at } => lf!("مسح المساحة الفارغة في {}", "Wipe the free space on {}", name(at.disk, at.offset)),
        Op::SetHidden { at, hidden: true, .. } => lf!("إخفاء {}", "Hide {}", name(at.disk, at.offset)),
        Op::SetHidden { at, hidden: false, letter: Some(l) } => lf!("إظهار {} بالحرف {}", "Show {} as {}", name(at.disk, at.offset), ltr(&format!("{l}:"))),
        Op::SetHidden { at, hidden: false, letter: None } => lf!("إظهار {}", "Show {}", name(at.disk, at.offset)),
        Op::Move { at, new_offset } => {
            if *new_offset < at.offset {
                lf!("نقل {} {} نحو بداية القرص", "Move {} {} towards the start of the disk", name(at.disk, at.offset), size(at.offset - new_offset))
            } else {
                lf!("نقل {} {} نحو نهاية القرص", "Move {} {} towards the end of the disk", name(at.disk, at.offset), size(new_offset - at.offset))
            }
        }
        Op::Copy { at, disk, letter, .. } => {
            let mut t = lf!("نسخ {} إلى القرص {}", "Copy {} to disk {}", name(at.disk, at.offset), disk);
            if let Some(l) = letter {
                t.push_str(&lf!(" بالحرف {}", " as {}", ltr(&format!("{l}:"))));
            }
            t
        }
        Op::CloneDisk { src, dst, fit: None } => lf!("استنساخ القرص {} إلى القرص {}", "Clone disk {} onto disk {}", src, dst),
        Op::CloneDisk { src, dst, fit: Some(f) } => {
            lf!("استنساخ القرص {} إلى القرص {}، مع {} بحجم {}", "Clone disk {} onto disk {}, with {} at {}", src, dst, name(*src, f.offset), size(f.size))
        }
        Op::Recover { size: s, fs, letter, .. } => {
            let mut t = lf!("استعادة قسم مفقود {} بنظام {}", "Recover a lost {} {} partition", size(*s), ltr(fs.ps_name()));
            if let Some(l) = letter {
                t.push_str(&lf!(" بالحرف {}", " as {}", ltr(&format!("{l}:"))));
            }
            t
        }
        Op::Merge { keep, gone, .. } => lf!("دمج {} في {}", "Merge {} into {}", name(gone.disk, gone.offset), name(keep.disk, keep.offset)),
        Op::RepairBoot => l!("إصلاح ملفات إقلاع Windows", "Repair Windows' boot files").into(),
        Op::RestoreTable { disk, .. } => lf!("استعادة جدول أقسام القرص {}", "Restore the partition table of disk {}", disk),
        Op::ResumeMove { disk, size: s, .. } => lf!("إكمال نقل قسم {} على القرص {}", "Finish moving the {} partition on disk {}", size(*s), disk),
        Op::SaveImage { disk, part: None, path, .. } => lf!("حفظ القرص {} في الصورة {}", "Save disk {} to the image {}", disk, ltr(file_name(path))),
        Op::SaveImage { part: Some(at), path, .. } => lf!("حفظ {} في الصورة {}", "Save {} to the image {}", name(at.disk, at.offset), ltr(file_name(path))),
        Op::RestoreImage { path, disk, .. } => lf!("استعادة الصورة {} على القرص {}", "Restore the image {} onto disk {}", ltr(file_name(path)), disk),
        Op::EraseDisk { disk, firmware: true, .. } => lf!("مسح القرص {} نهائيًا بالمسح الآمن للقرص نفسه", "Erase disk {} for good with the disk's own secure erase", disk),
        Op::EraseDisk { disk, .. } => lf!("مسح القرص {} نهائيًا بكتابة أصفار فوقه كله", "Erase disk {} for good with zeros over every sector", disk),
    }
}

/// What an operation means for the data, shown under it in the review.
pub fn op_note(op: &Op) -> &'static str {
    match op {
        Op::Initialize { .. } => l!("يكتب جدول أقسام جديدًا على قرص فارغ.", "Writes a new partition table on an empty disk."),
        Op::ConvertStyle { .. } => l!(
            "تبقى الأقسام وملفاتها في أماكنها، ويُكتب جدول الأقسام وحده من جديد.",
            "Partitions and their files stay where they are; only the partition table is written again."
        ),
        Op::Create { .. } => l!("يُنشأ في مساحة غير مخصصة، ولا يمسّ الأقسام الأخرى.", "Made in unallocated space; other partitions are not touched."),
        Op::Delete { .. } => l!("تُحذف كل ملفات هذا القسم نهائيًا.", "Every file on this partition is permanently deleted."),
        Op::Format { full: true, .. } => l!(
            "يُكتب فوق كل قطاع، فلا يمكن استرجاع أي ملف قديم بأي برنامج. يستغرق وقتًا طويلًا على الأقسام الكبيرة.",
            "Every sector is overwritten, so no old file can be recovered by any tool. Takes a long time on large partitions."
        ),
        Op::Format { .. } => l!("تُمسح كل ملفات هذا القسم نهائيًا.", "Every file on this partition is permanently erased."),
        Op::Resize { at, new_size } if *new_size < at.size => {
            l!("تبقى الملفات كما هي، وتصير المساحة المحررة غير مخصصة.", "Files stay as they are; the freed space becomes unallocated.")
        }
        Op::Resize { .. } => l!("تبقى الملفات كما هي، ويأخذ القسم المساحة غير المخصصة بعده.", "Files stay as they are; the partition takes the unallocated space after it."),
        Op::SetLetter { .. } => l!("البرامج التي تشير إلى الحرف القديم قد تحتاج إلى ضبط.", "Programs that point to the old letter may need updating."),
        Op::SetLabel { .. } => l!("يتغير الاسم الظاهر في المستكشف فقط.", "Only the name shown in File Explorer changes."),
        Op::ConvertNtfs { .. } => l!("تبقى الملفات كما هي. لا يرجع إلى FAT32 إلا بالتنسيق.", "Files stay as they are. Going back to FAT32 takes a format."),
        Op::Check { .. } => l!(
            "يُفحص نظام الملفات وتُصلح أخطاؤه. قد يُفصل القسم لحظات أثناء الإصلاح، وقسم Windows يُصلح عند إعادة التشغيل.",
            "The file system is checked and repaired. The partition may go offline for a moment; the Windows partition is repaired at the next restart."
        ),
        Op::WipeFree { .. } => l!(
            "تبقى الملفات، ويُكتب فوق المساحة الفارغة فلا تُسترجع الملفات المحذوفة. قد يستغرق ساعات.",
            "Files stay; the free space is overwritten so deleted files can't be recovered. May take hours."
        ),
        Op::SetHidden { hidden: true, .. } => l!("يختفي من المستكشف ويفقد حرفه، وتبقى ملفاته سليمة.", "It disappears from File Explorer and loses its letter; its files stay intact."),
        Op::SetHidden { .. } => l!("يظهر في المستكشف من جديد.", "It shows in File Explorer again."),
        Op::Move { .. } => l!(
            "تنتقل البيانات قطاعًا قطاعًا ثم يتغير موضع القسم في الجدول. لا تُطفئ الجهاز أثناء النقل: انقطاع الكهرباء في منتصفه قد يُتلف القسم.",
            "The data move sector by sector, then the table points to the new place. Don't turn the PC off meanwhile: a power cut midway can damage the partition."
        ),
        Op::Copy { .. } => l!(
            "يبقى الأصل كما هو، وتُكتب نسخة منه في المساحة غير المخصصة. القسم المستعمل يُنسخ من لقطة ثابتة له.",
            "The original stays as it is; a copy is written to the unallocated space. A partition in use is copied from a frozen snapshot of it."
        ),
        Op::CloneDisk { .. } => l!(
            "تُحذف كل أقسام القرص الهدف وملفاته، ويصير نسخة من القرص المصدر.",
            "Every partition and file on the target disk is deleted; it becomes a copy of the source disk."
        ),
        Op::Recover { .. } => l!(
            "يُكتب مدخل القسم في الجدول من جديد فوق بياناته التي بقيت، ولا يُمسح شيء.",
            "The partition's entry is written back over the data that remained; nothing is erased."
        ),
        Op::Merge { .. } => l!(
            "تُنسخ ملفات القسم الثاني إلى مجلد في الأول، ثم يُحذف ويتوسع الأول مكانه. لا يُحذف شيء إن تعذّر نسخ أي ملف.",
            "The second partition's files are copied into a folder on the first; then it is deleted and the first grows over it. Nothing is deleted if any file fails to copy."
        ),
        Op::RepairBoot => l!(
            "يكتب Windows ملفات الإقلاع وقائمته من جديد في قسم الإقلاع، من نسخة Windows العاملة.",
            "Windows writes its boot files and boot menu again to the boot partition, from the running Windows."
        ),
        Op::RestoreTable { .. } => l!(
            "يُكتب الجدول المحفوظ مكان الجدول الحالي، ولا يُمسّ أي قطاع من الأقسام: تعود الأقسام إلى حيث كانت يوم حُفظ، بحروفها إن كانت متاحة. ما أُنشئ أو نُقل بعدها يضيع أثره من الجدول. يُحفظ الجدول الحالي أولًا، فيمكن التراجع.",
            "The saved table replaces the current one and no sector of any partition is touched: partitions point back to where they were when it was saved, with their drive letters if those are free. Partitions made or moved since then drop out of the table. The current table is saved first, so this can be undone."
        ),
        Op::SaveImage { .. } => l!(
            "تُنسخ الأقسام إلى ملف صورة VHDX، ولا يتغير شيء على القرص. الأقسام المستعملة تُقرأ من نسخة ظل، ومن NTFS تُنسخ المساحة المستعملة فقط. يفتح Windows الملف كقرص بالنقر عليه مرتين، فتُستعرض ملفاته.",
            "The partitions are copied to a VHDX image file and nothing on the disk changes. Partitions in use are read from a shadow copy, and on NTFS only the space in use is copied. Windows opens the file as a disk when you double-click it, so its files can be browsed."
        ),
        Op::EraseDisk { .. } => l!(
            "يذهب كل ما على القرص نهائيًا: الأقسام والملفات وجدول الأقسام، ولا شيء يعيده. يبقى القرص فارغًا غير مهيأ.",
            "Everything on the disk is gone for good: partitions, files and the partition table, and nothing can bring it back. The disk is left empty, not initialized."
        ),
        Op::RestoreImage { .. } => l!(
            "يُمسح كل ما على القرص ويُكتب مكانه ما في الصورة، بهوية الأقراص المحفوظة فيها. يُحفظ جدول الأقسام الحالي أولًا.",
            "Everything on the disk is erased and replaced with what the image holds, with the disk identity saved in it. The current partition table is saved first."
        ),
        Op::ResumeMove { .. } => l!(
            "يُكمل النقل من حيث توقف بحسب سجل تقدّمه، ثم يُكتب الجدول. يبقى القسم مخفيًا عن Windows حتى يكتمل النقل، فلا تُقرأ ملفاته قبل ذلك.",
            "The move goes on from where its progress journal says it stopped, then the table is written. The partition stays hidden from Windows until the move is complete, so its files can't be opened before then."
        ),
    }
}

/// Why the planner refused, in plain words.
pub fn op_error(e: &OpError) -> String {
    match e {
        OpError::NoDisk => l!("لم يعد هذا القرص موجودًا. حدّث القائمة.", "This disk is no longer there. Refresh the list.").into(),
        OpError::NoPartition | OpError::Changed => {
            l!("تغيّر القرص منذ قراءته. حدّث القائمة ثم أعد المحاولة.", "The disk changed since it was read. Refresh, then try again.").into()
        }
        OpError::Dynamic => l!("قرص ديناميكي: يعرضه البرنامج ولا يعدّله.", "Dynamic disk: the app shows it but doesn't change it.").into(),
        OpError::NotRaw => l!("القرص مهيأ بالفعل.", "The disk is already initialized.").into(),
        OpError::WindowsVolume => l!("يعمل Windows من هذا القسم، فلا يُحذف ولا يُنسَّق ولا يتغير حرفه.", "Windows runs from this partition: it can't be deleted, formatted or re-lettered.").into(),
        OpError::Protected(k) => lf!("{} يحتاجه Windows للإقلاع أو الاسترداد، فيحميه البرنامج.", "The {} is needed to start or recover Windows, so it's protected.", kind_name(*k)),
        OpError::NoVolume => l!("لا يحمل هذا القسم وحدة تخزين يمكن تسميتها.", "This partition has no volume to name.").into(),
        OpError::ResizeFs => l!("يغيّر Windows حجم أقسام NTFS وReFS فقط.", "Windows resizes NTFS and ReFS partitions only.").into(),
        OpError::TooSmall => l!("الحجم أصغر من المسموح: الملفات تحتاج إلى هذه المساحة.", "That's smaller than allowed: the files need this space.").into(),
        OpError::TooLarge => l!("لا توجد مساحة غير مخصصة بعد القسم تكفي لهذا الحجم.", "There isn't enough unallocated space after the partition.").into(),
        OpError::NoRoom => l!("لا يتسع المكان المختار لهذا الحجم.", "The chosen space can't hold that size.").into(),
        OpError::MbrFull => l!("جدول MBR يتسع لأربعة أقسام أساسية فقط.", "An MBR table holds only four primary partitions.").into(),
        OpError::LetterTaken(c) => lf!("الحرف {} مستخدم.", "The letter {} is in use.", ltr(&format!("{c}:"))),
        OpError::BadLetter => l!("اختر حرفًا من D إلى Z.", "Choose a letter from D to Z.").into(),
        OpError::BadLabel => l!("الاسم يحتوي على رموز لا يقبلها Windows، مثل : أو ؟ أو *.", "The name contains characters Windows doesn't accept, like : ? or *.").into(),
        OpError::LabelTooLong(n) => lf!("الاسم أطول من {} حرفًا لهذا النظام.", "The name is longer than {} characters for this file system.", n),
        OpError::FsTooLarge(fs) => lf!("لا يُنسّق Windows قسمًا بنظام {} أكبر من 32 غيغابايت.", "Windows can't format a {} partition larger than 32 GB.", ltr(fs.ps_name())),
        OpError::NotAligned => l!("الحجم يجب أن يكون بالميغابايت الكاملة.", "The size must be whole megabytes.").into(),
        OpError::Nothing => l!("لا يوجد تغيير.", "Nothing would change.").into(),
        OpError::NotEmpty => l!("على القرص أقسام. احذفها أولًا لتغيير نوع الجدول.", "The disk has partitions. Delete them first to change its table type.").into(),
        OpError::SystemDisk => l!("Windows يعمل من هذا القرص، فلا يتغير نوع جدوله.", "Windows runs from this disk, so its table type can't change.").into(),
        OpError::Raw => l!("القرص غير مهيأ بعد. هيّئه أولًا.", "The disk isn't initialized yet. Initialize it first.").into(),
        OpError::MbrTooBig => l!("جدول MBR لا يستعمل أكثر من 2 تيرابايت، والقرص أكبر من ذلك.", "An MBR table can't use more than 2 TB, and this disk is larger.").into(),
        OpError::NotFat => l!("يتحول إلى NTFS ما كان بنظام FAT32 فقط.", "Only FAT32 converts to NTFS.").into(),
        OpError::NeedsLetter => l!("أعطِ القسم حرفًا أولًا: هذه الأداة تعمل عبر حرف القرص.", "Give the partition a letter first: this tool works through the drive letter.").into(),
        OpError::CheckFs => l!("يفحص Windows أنظمة NTFS وFAT32 وexFAT فقط (ReFS يصلح نفسه).", "Windows checks NTFS, FAT32 and exFAT only (ReFS repairs itself).").into(),
        OpError::Hidden => l!("القسم مخفي. أظهره أولًا.", "The partition is hidden. Show it first.").into(),
        OpError::NoSplit => l!("لا مساحة فارغة تكفي لقسم جديد: الملفات تملأ القسم تقريبًا.", "Not enough free space for a new partition: the files nearly fill it.").into(),
        OpError::Logical => l!("لا يتم هذا مع الأقسام المنطقية داخل قسم ممتد.", "This can't be done with logical partitions inside an extended partition.").into(),
        OpError::SameDisk => l!("اختر قرصًا آخر هدفًا للاستنساخ.", "Choose another disk to clone onto.").into(),
        OpError::DiskTooSmall(n) => lf!("القرص الهدف أصغر من اللازم: يحتاج إلى {} على الأقل.", "The target disk is too small: it needs at least {}.", size(*n)),
        OpError::NoType(k) => lf!("لا مقابل لنوع «{}» في الجدول الآخر.", "The other table type has no equivalent for “{}”.", kind_name(*k)),
        OpError::NotNext => l!("لا قسم بعده مباشرة ليُدمج فيه.", "There's no partition right after it to merge.").into(),
        OpError::NoSpaceForFiles(n) => lf!(
            "لا تتسع المساحة الفارغة فيه لملفات القسم الآخر: يحتاج إلى {} فارغة.",
            "Its free space can't hold the other partition's files: it needs {} free.",
            size(*n)
        ),
        OpError::BadFolder => l!("اسم المجلد فارغ أو فيه رموز لا يقبلها Windows.", "The folder name is empty or has characters Windows doesn't accept.").into(),
        OpError::BadTable => l!(
            "الجدول المحفوظ تالف أو لا يناسب هذا القرص.",
            "The saved table is damaged or doesn't fit this disk."
        )
        .into(),
        OpError::BadImagePath => l!(
            "اختر ملف صورة بامتداد ‎.vhdx‎ على محرك له حرف.",
            "Choose an image file ending in .vhdx on a drive with a letter."
        )
        .into(),
        OpError::ImageOnSource => l!(
            "لا يوضع ملف الصورة على ما يُحفظ فيها، ولا على القرص الذي تُستعاد إليه.",
            "The image file can't sit on what it saves, or on the disk it is restored to."
        )
        .into(),
        OpError::NoSpaceForImage(n) => lf!(
            "لا تتسع مساحة المحرك الفارغة للصورة: تحتاج نحو {}.",
            "The drive hasn't enough free space for the image: it needs about {}.",
            size(*n)
        ),
        OpError::EncryptedOnSystemDisk => l!(
            "هذا القسم مشفّر بـ BitLocker وعلى القرص الذي يعمل منه Windows. لا يُنقل القسم المشفّر إلا والقرص موقوف عن Windows، وهذا القرص لا يمكن إيقافه. يمكن تغيير حجمه بدل نقله.",
            "This volume is encrypted with BitLocker and is on the disk Windows runs from. An encrypted volume moves only while Windows sets its disk aside, which this disk can't be. It can be resized instead."
        )
        .into(),
        OpError::Encrypted => l!(
            "يعمل Windows من هذا القسم المشفّر بـ BitLocker، فلا يمكن قفله ولا قراءة قطاعاته المشفّرة أثناء عمله. أوقف BitLocker له أولًا (لوحة التحكم، تشفير محرك BitLocker)، ثم أعد المحاولة.",
            "Windows runs from this BitLocker-encrypted volume, so it can't be locked, or read as it is encrypted, while Windows runs. Turn BitLocker off for it first (Control Panel, BitLocker Drive Encryption), then try again."
        )
        .into(),
    }
}

/// What a completed operation reported (see rpm-core's scripts), in words; empty when nothing.
/// The engine may report several things at once, separated by spaces.
pub fn op_result(op: &Op, note: &str) -> String {
    let parts: Vec<String> = note.split_whitespace().map(|n| one_result(op, n)).filter(|t| !t.is_empty()).collect();
    if parts.is_empty() { one_result(op, note) } else { parts.join(" ") }
}

fn one_result(op: &Op, note: &str) -> String {
    match (op, note) {
        (Op::Check { .. }, "clean") => l!("لا أخطاء في نظام الملفات.", "No file system errors.").into(),
        (Op::Check { .. }, "fixed") => l!("وُجدت أخطاء وأُصلحت.", "Errors were found and repaired.").into(),
        (Op::Check { .. }, "scheduled") => l!(
            "وُجدت أخطاء، وتُصلح عند إعادة تشغيل الجهاز القادمة.",
            "Errors were found; they will be repaired when the PC next restarts."
        )
        .into(),
        (Op::Check { .. }, n) if n.starts_with("fixed:") => lf!("انتهى الإصلاح: {}", "Repair finished: {}", ltr(&n[6..])),
        (Op::ConvertStyle { .. }, "firmware") => l!(
            "صار قرص النظام GPT. اضبط البرنامج الثابت (BIOS) على UEFI قبل الإقلاع القادم، وإلا لن يبدأ Windows.",
            "The system disk is now GPT. Switch the firmware (BIOS) to UEFI before the next start, or Windows won't start."
        )
        .into(),
        (Op::CloneDisk { .. }, "clone-boot") => l!(
            "النسخة تحمل هوية القرص الأصلي فيبقيها Windows غير متصلة ما دام القرصان موصولين. للإقلاع منها افصل القرص القديم في المرة الأولى.",
            "The copy carries the original disk's identity, so Windows keeps it offline while both are connected. To start from it, disconnect the old disk the first time."
        )
        .into(),
        (Op::CloneDisk { .. }, "winre") => l!(
            "صُنعت النسخة، لكن Windows لم يُعد تسجيل بيئة الاسترداد على هذا القرص. شغّل «reagentc /enable» بصلاحية المسؤول.",
            "The copy is made, but Windows didn't register its recovery tools on this disk again. Run “reagentc /enable” as administrator."
        )
        .into(),
        (Op::CloneDisk { .. }, "fit-source-smaller") => l!(
            "صُنعت النسخة، لكن القسم الذي صغُر لأجلها في القرص الأصلي لم يعد إلى حجمه: ملفاته كلها فيه، والمساحة بعده غير مخصصة. كبّره من «تغيير الحجم».",
            "The copy is made, but the partition shrunk for it on the original disk didn't grow back to its size: its files are all there, and the space after it is unallocated. Extend it with Resize."
        )
        .into(),
        (Op::Move { .. } | Op::ResumeMove { .. }, "bitlocker-suspended") => l!(
            "نُقل القسم، لكن حماية BitLocker له ما زالت معلّقة. استأنفها من لوحة التحكم، تشفير محرك BitLocker.",
            "The partition moved, but its BitLocker protection is still suspended. Resume it in Control Panel, BitLocker Drive Encryption."
        )
        .into(),
        (Op::Move { .. }, "winre") => l!(
            "نُقل القسم، لكن Windows لم يُعد تسجيل بيئة الاسترداد. شغّل «reagentc /enable» بصلاحية المسؤول.",
            "The partition moved, but Windows didn't register its recovery tools again. Run “reagentc /enable” as administrator."
        )
        .into(),
        (Op::RestoreTable { .. }, n) if n.starts_with("letters:") => lf!(
            "عاد الجدول، لكن هذه الحروف مستعملة الآن فأعطى Windows الأقسام حروفًا أخرى: {}",
            "The table is back, but these drive letters are in use now, so Windows gave the partitions others: {}",
            ltr(&n[8..])
        ),
        (Op::EraseDisk { .. }, "firmware") => l!(
            "مسح متحكم القرص كل شيء، ومعه المساحات الاحتياطية المخفية. القرص الآن فارغ؛ هيّئه قبل استعماله.",
            "The disk's controller erased everything, its hidden spare areas too. The disk is empty now; initialize it before use."
        )
        .into(),
        (Op::EraseDisk { .. }, "zeros") => l!(
            "كُتبت أصفار فوق كل قطاع. القرص الآن فارغ؛ هيّئه قبل استعماله.",
            "Zeros were written over every sector. The disk is empty now; initialize it before use."
        )
        .into(),
        (Op::EraseDisk { .. }, "zeros-instead") => l!(
            "لا يقدر متحكم هذا القرص على مسح نفسه، فكُتبت أصفار فوق كل قطاع بدلًا من ذلك. قد تبقى بيانات قديمة في المساحات الاحتياطية التي يخفيها SSD.",
            "This disk's controller can't erase itself, so zeros were written over every sector instead. Spare areas an SSD keeps hidden may still hold old data."
        )
        .into(),
        (Op::RepairBoot, "boot") => l!("كُتبت ملفات الإقلاع من جديد.", "The boot files were written again.").into(),
        _ => String::new(),
    }
}

pub fn ago(unix: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(unix);
    let s = now.saturating_sub(unix);
    match s {
        0..60 => l!("الآن", "just now").into(),
        60..3600 => lf!("قبل {}", "{} ago", crate::lang::count((s / 60) as usize, ["دقيقة", "دقيقتين", "دقائق", "دقيقة"], ["minute", "minutes"])),
        3600..86400 => lf!("قبل {}", "{} ago", crate::lang::count((s / 3600) as usize, ["ساعة", "ساعتين", "ساعات", "ساعة"], ["hour", "hours"])),
        86400..172800 => l!("أمس", "yesterday").into(),
        _ => lf!("قبل {}", "{} ago", crate::lang::count((s / 86400) as usize, ["يوم", "يومين", "أيام", "يومًا"], ["day", "days"])),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_naturally() {
        assert_eq!(size_short(512 * MIB), "512 MB");
        assert_eq!(size_short(1536 * MIB), "1.5 GB");
        assert_eq!(size(2 * TIB), "2.0 تيرابايت");
    }
}
