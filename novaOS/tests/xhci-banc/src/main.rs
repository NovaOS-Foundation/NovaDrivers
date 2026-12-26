// SPDX-License-Identifier: MIT
//! Banc UEFI des lots 1 et 2 de la pile USB v0.26.0 (QEMU seulement).
//!
//! Avant la sortie du firmware : repère qemu-xhci (1b36:000d) par ECAM,
//! réserve 2 Mio sous 4 Gio, calibre le TSC. Après ExitBootServices : le
//! firmware n'utilise plus le contrôleur ; le cœur `xhci` le reprend,
//! le réinitialise, publie 300 No Op puis énumère chaque port connecté.
//! Lignes `NVXHCI1 …` sur COM1 et à l'écran.
//!
//! Lot 2 : le contrôleur est repris une seconde fois, comme par une nouvelle
//! incarnation, et la pile complète tourne sous les ordres du pilote d'essai
//! (voir `essai`). Lignes `NVXHCI2 …`, puis extinction.
//!
//! Tout autre contrôleur est refusé : sur matériel physique ce serait un
//! essai actif DMA, hors de toute autorisation (A8 fermé).
#![no_std]
#![no_main]

macro_rules! dire {
    ($c:expr, $($a:tt)*) => {{
        use core::fmt::Write;
        let mut l = $crate::Ligne::neuve();
        let _ = write!(l, $($a)*);
        l.fin($c);
    }};
}

mod acpi;
mod ecran;
mod essai;

use core::fmt::Write;
use core::ptr::{null_mut, read_volatile, write_bytes, write_volatile};
use ecran::{Couleur, Ecran};
use r_efi::efi::{self, Status, SystemTable};
use r_efi::protocols::graphics_output;
use xhci::registres::nom_vitesse;
use xhci::trb::nom_cc;
use xhci::usb::nom_classe;
use xhci::{Controleur, Dma, Erreur, Materiel};

const VERSION: &str = "NovaOS banc xHCI v2";
const POOL_PAGES: usize = 512;
const QEMU_XHCI: u32 = 0x000d_1b36;

static mut RT: *mut efi::RuntimeServices = null_mut();
static mut ECRAN: Option<Ecran> = None;
static mut LIGNE: u32 = 0;

fn eteindre() -> ! {
    // SAFETY: services Runtime valides avant et après la sortie EFI.
    unsafe {
        let rt = RT;
        if !rt.is_null() {
            ((*rt).reset_system)(efi::RESET_SHUTDOWN, Status::SUCCESS, 0, null_mut());
        }
    }
    loop {
        core::hint::spin_loop()
    }
}

// --- Sortie : COM1 et écran -------------------------------------------------

fn outb(port: u16, v: u8) {
    // SAFETY: port série COM1 de la plateforme QEMU.
    unsafe { core::arch::asm!("out dx, al", in("dx") port, in("al") v, options(nomem, nostack, preserves_flags)) }
}
fn inb(port: u16) -> u8 {
    let v: u8;
    // SAFETY: idem.
    unsafe { core::arch::asm!("in al, dx", in("dx") port, out("al") v, options(nomem, nostack, preserves_flags)) }
    v
}
fn serie(b: u8) {
    for _ in 0..100_000 {
        if inb(0x3fd) & 0x20 != 0 {
            break;
        }
    }
    outb(0x3f8, b);
}

/// Octet reçu sur COM1, s'il y en a un.
fn ordre() -> Option<u8> {
    (inb(0x3fd) & 1 != 0).then(|| inb(0x3f8))
}

/// Tampon d'une ligne, émise par `fin()`.
struct Ligne {
    b: [u8; 200],
    n: usize,
}
impl Write for Ligne {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for c in s.bytes() {
            if self.n < self.b.len() {
                self.b[self.n] = c;
                self.n += 1;
            }
        }
        Ok(())
    }
}
impl Ligne {
    fn neuve() -> Self {
        Self { b: [0; 200], n: 0 }
    }
    fn fin(&self, c: Couleur) {
        for &x in &self.b[..self.n] {
            serie(x);
        }
        serie(b'\r');
        serie(b'\n');
        // SAFETY: monofil ; l'écran est fixé avant toute émission.
        unsafe {
            if let Some(e) = ECRAN {
                let (_, h) = e.cases();
                if LIGNE >= h {
                    e.effacer();
                    LIGNE = 0;
                }
                e.ecrire(0, LIGNE, core::str::from_utf8(&self.b[..self.n]).unwrap_or("?"), c);
                LIGNE += 1;
            }
        }
    }
}


#[panic_handler]
fn panic(i: &core::panic::PanicInfo) -> ! {
    let mut l = Ligne::neuve();
    let _ = write!(l, "NVXHCI1 verdict=PANIQUE ");
    if let Some(p) = i.location() {
        let _ = write!(l, "{}:{}", p.file(), p.line());
    }
    l.fin(ecran::ROUGE);
    eteindre()
}

// --- Temps ------------------------------------------------------------------

fn tsc() -> u64 {
    // SAFETY: RDTSC disponible.
    unsafe { core::arch::x86_64::_rdtsc() }
}

// --- PCI par ECAM -------------------------------------------------------------

#[derive(Clone, Copy)]
struct Ecam {
    base: u64,
    debut: u8,
    fin: u8,
}
impl Ecam {
    fn adr(&self, b: u8, d: u8, f: u8, off: u16) -> *mut u32 {
        (self.base + ((b as u64) << 20 | (d as u64) << 15 | (f as u64) << 12 | off as u64)) as usize as *mut u32
    }
    fn lire(&self, b: u8, d: u8, f: u8, off: u16) -> u32 {
        // SAFETY: fenêtre ECAM décrite par la MCFG, identité physique.
        unsafe { read_volatile(self.adr(b, d, f, off)) }
    }
    fn ecrire(&self, b: u8, d: u8, f: u8, off: u16, v: u32) {
        // SAFETY: idem ; seul le registre COMMAND du xHCI retenu est écrit.
        unsafe { write_volatile(self.adr(b, d, f, off), v) }
    }
}

// --- Liaison matérielle : identité physique ------------------------------------

struct Uefi {
    bar: u64,
    pool: u64,
    taille: usize,
    suivant: usize,
    tsc_par_us: u64,
}

impl Materiel for Uefi {
    fn lire32(&mut self, off: u32) -> u32 {
        // SAFETY: BAR0 du xHCI (64 Kio annoncés par qemu-xhci).
        unsafe { read_volatile((self.bar + off as u64) as usize as *const u32) }
    }
    fn ecrire32(&mut self, off: u32, v: u32) {
        // SAFETY: idem.
        unsafe { write_volatile((self.bar + off as u64) as usize as *mut u32, v) }
    }
    fn dma(&mut self, octets: usize, align: usize) -> Result<Dma, Erreur> {
        let mut o = (self.suivant + align - 1) & !(align - 1);
        let a = self.pool as usize + o;
        if (a >> 16) != ((a + octets - 1) >> 16) {
            o = ((a + 0xffff) & !0xffff) - self.pool as usize;
        }
        if octets == 0 || o + octets > self.taille {
            return Err(Erreur::Memoire);
        }
        self.suivant = o + octets;
        let p = (self.pool as usize + o) as *mut u8;
        // SAFETY: plage interne au pool LOADER_DATA réservé.
        unsafe { write_bytes(p, 0, octets) };
        Ok(Dma { iova: p as u64, ptr: p, octets })
    }
    fn attendre_us(&mut self, us: u32) {
        let fin = tsc() + us as u64 * self.tsc_par_us;
        while tsc() < fin {
            core::hint::spin_loop();
        }
    }
}

#[unsafe(no_mangle)]
pub extern "efiapi" fn efi_main(image: efi::Handle, st: *mut SystemTable) -> Status {
    // SAFETY: table système fournie par le firmware.
    unsafe { principal(image, st) }
}

unsafe fn principal(image: efi::Handle, st: *mut SystemTable) -> Status {
    let st_ = unsafe { &*st };
    let bs = unsafe { &*st_.boot_services };
    unsafe { RT = st_.runtime_services };
    unsafe { (bs.set_watchdog_timer)(0, 0, 0, null_mut()) };

    // Écran GOP, mode courant.
    let mut gop: *mut graphics_output::Protocol = null_mut();
    let mut g = graphics_output::PROTOCOL_GUID;
    if unsafe { (bs.locate_protocol)(&mut g, null_mut(), (&mut gop as *mut *mut graphics_output::Protocol).cast()) } == Status::SUCCESS
        && !gop.is_null()
    {
        unsafe {
            let m = &*(*gop).mode;
            let i = &*m.info;
            ECRAN = Ecran::neuf(
                m.frame_buffer_base,
                i.horizontal_resolution,
                i.vertical_resolution,
                i.pixels_per_scan_line,
                i.pixel_format,
                [i.pixel_information.red_mask, i.pixel_information.green_mask, i.pixel_information.blue_mask],
                m.frame_buffer_size as u64,
            );
            if let Some(e) = ECRAN {
                e.effacer();
            }
        }
    }
    dire!(ecran::JAUNE, "NVXHCI1 debut version=\"{}\" QEMU seulement", VERSION);

    // ACPI → MCFG → ECAM.
    let mut rsdp = 0u64;
    unsafe {
        for i in 0..st_.number_of_table_entries.min(256) {
            let c = &*st_.configuration_table.add(i);
            if c.vendor_guid == efi::ACPI_20_TABLE_GUID {
                rsdp = c.vendor_table as u64;
            }
        }
    }
    let Some(rac) = acpi::racine(rsdp) else {
        dire!(ecran::ROUGE, "NVXHCI1 verdict=REFUS raison=\"RSDP/XSDT absent\"");
        eteindre()
    };
    let mut mcfg = acpi::Table::<256> { d: [0; 256], n: 0, adr: 0, somme_ok: false, annoncee: 0 };
    let ecam = match acpi::chercher(&rac, b"MCFG", &mut mcfg).then(|| acpi::ecam(mcfg.octets())).flatten() {
        Some((base, debut, fin)) => Ecam { base, debut, fin },
        None => {
            dire!(ecran::ROUGE, "NVXHCI1 verdict=REFUS raison=\"MCFG absente\"");
            eteindre()
        }
    };

    // Recherche du xHCI (classe 0C0330).
    let mut trouve = None;
    let mut nb_xhci = 0;
    'bus: for b in ecam.debut..=ecam.fin {
        for d in 0..32u8 {
            for f in 0..8u8 {
                let id = ecam.lire(b, d, f, 0);
                if id & 0xffff == 0xffff {
                    if f == 0 {
                        break;
                    }
                    continue;
                }
                if ecam.lire(b, d, f, 8) >> 8 == 0x0c0330 {
                    nb_xhci += 1;
                    dire!(ecran::BLANC, "NVXHCI1 pci bdf={:02x}:{:02x}.{} id={:04x}:{:04x}", b, d, f, id & 0xffff, id >> 16);
                    if trouve.is_none() {
                        trouve = Some((b, d, f, id));
                    }
                }
                if f == 0 && (ecam.lire(b, d, f, 0x0c) >> 16) & 0x80 == 0 {
                    break;
                }
            }
        }
        if b == 0xff {
            break 'bus;
        }
    }
    let Some((b, d, f, id)) = trouve else {
        dire!(ecran::ROUGE, "NVXHCI1 verdict=REFUS raison=\"aucun xHCI\"");
        eteindre()
    };
    if id != QEMU_XHCI {
        dire!(ecran::ROUGE, "NVXHCI1 verdict=REFUS raison=\"controleur non QEMU : essai actif interdit\"");
        eteindre()
    }
    let b0 = ecam.lire(b, d, f, 0x10);
    let bar = if (b0 >> 1) & 3 == 2 { (b0 & !0xf) as u64 | (ecam.lire(b, d, f, 0x14) as u64) << 32 } else { (b0 & !0xf) as u64 };
    if bar == 0 || b0 & 1 != 0 {
        dire!(ecran::ROUGE, "NVXHCI1 verdict=REFUS raison=\"BAR0 non affecte\"");
        eteindre()
    }
    let cmd = ecam.lire(b, d, f, 4) & 0xffff;
    // Décodage mémoire et maîtrise du bus ; état non modifié (0 sur les bits RW1C).
    ecam.ecrire(b, d, f, 4, cmd | 0x6);
    dire!(ecran::BLANC, "NVXHCI1 bar0={:#x} command={:#06x}->{:#06x} xhci={}", bar, cmd, ecam.lire(b, d, f, 4) & 0xffff, nb_xhci);

    // Pool DMA sous 4 Gio.
    let mut pool: efi::PhysicalAddress = 0xffff_ffff;
    if unsafe { (bs.allocate_pages)(efi::ALLOCATE_MAX_ADDRESS, efi::LOADER_DATA, POOL_PAGES, &mut pool) } != Status::SUCCESS {
        dire!(ecran::ROUGE, "NVXHCI1 verdict=REFUS raison=\"pool DMA\"");
        eteindre()
    }
    let a = tsc();
    unsafe { (bs.stall)(100_000) };
    let tsc_par_us = ((tsc() - a) / 100_000).max(1);
    dire!(ecran::BLANC, "NVXHCI1 pool={:#x} pages={} tsc_mhz={}", pool, POOL_PAGES, tsc_par_us);

    // Sortie du firmware : il cesse d'utiliser le contrôleur.
    let mut carte = [0u8; 16384];
    let mut ok = false;
    for _ in 0..4 {
        let mut taille = carte.len();
        let mut cle = 0usize;
        let mut td = 0usize;
        let mut ver = 0u32;
        if unsafe { (bs.get_memory_map)(&mut taille, carte.as_mut_ptr().cast(), &mut cle, &mut td, &mut ver) } != Status::SUCCESS {
            continue;
        }
        if unsafe { (bs.exit_boot_services)(image, cle) } == Status::SUCCESS {
            ok = true;
            break;
        }
    }
    if !ok {
        dire!(ecran::ROUGE, "NVXHCI1 verdict=REFUS raison=\"ExitBootServices\"");
        eteindre()
    }
    dire!(ecran::BLANC, "NVXHCI1 ebs=1");

    let hw = Uefi { bar, pool, taille: POOL_PAGES * 4096, suivant: 0, tsc_par_us };
    let t0 = tsc();
    let mut c = match Controleur::initialiser(hw) {
        Ok(c) => c,
        Err(e) => {
            dire!(ecran::ROUGE, "NVXHCI1 init erreur={:?}", e);
            dire!(ecran::ROUGE, "NVXHCI1 verdict=ECHEC etape=init");
            attendre_et_eteindre(tsc_par_us)
        }
    };
    let k = c.cap;
    dire!(ecran::VERT, "NVXHCI1 init us={} version={:#06x} slots={}/{} ports={} intrs={} csz64={} ac64={} scratchpad={} pagesize={:#x}",
        (tsc() - t0) / tsc_par_us, k.version, c.bilan.slots_actives, k.max_slots, k.max_ports, k.max_intrs, k.csz64 as u8, k.ac64 as u8, k.scratchpad, k.pagesize);
    dire!(ecran::BLANC, "NVXHCI1 reprise en_marche={} bios={} arret_us={} reset_us={} usbsts={:#x} legacy={}",
        c.bilan.trouve_en_marche as u8, c.bilan.bios_detenteur as u8, c.bilan.us_arret, c.bilan.us_reset, c.bilan.usbsts, k.legacy.is_some() as u8);
    for p in &k.protocoles[..k.nb_protocoles] {
        dire!(ecran::BLANC, "NVXHCI1 protocole usb={}.{} ports={}..{}", p.majeure, p.mineure >> 4, p.premier_port, p.premier_port as u16 + p.nb_ports as u16 - 1);
    }

    let mut echecs = 0u32;
    let t1 = tsc();
    let mut nops = 0;
    for _ in 0..300 {
        match c.no_op() {
            Ok(()) => nops += 1,
            Err(e) => {
                dire!(ecran::ROUGE, "NVXHCI1 noop erreur={:?}", e);
                echecs += 1;
                break;
            }
        }
    }
    dire!(ecran::BLANC, "NVXHCI1 noop ok={}/300 us={}", nops, (tsc() - t1) / tsc_par_us);

    // Laisser les liaisons s'établir après le reset du contrôleur.
    c.hw.attendre_us(200_000);
    c.drainer();
    let connectes = c.ports_connectes();
    let mut enumeres = 0u32;
    for p in 1..=c.cap.max_ports.min(63) {
        if connectes & 1 << p == 0 {
            continue;
        }
        let t = tsc();
        match c.enumerer(p) {
            Ok(x) => {
                enumeres += 1;
                dire!(ecran::VERT, "NVXHCI1 periph port={} usb={} vitesse=\"{}\" slot={} adresse={} etat_slot={} mps0={} vid={:04x} pid={:04x} bcd={:04x} classe={:02x}/{:02x}/{:02x} us={}",
                    p, c.protocole(p), nom_vitesse(x.vitesse), x.slot, x.adresse, x.etat_slot, x.mps0, x.device.vid, x.device.pid, x.device.bcd_usb,
                    x.config.classe_if, x.config.sous_classe_if, x.config.protocole_if, (tsc() - t) / tsc_par_us);
                dire!(ecran::BLANC, "NVXHCI1 config port={} valeur={} interfaces={} endpoints={} octets={} attributs={:#04x} type=\"{}\"",
                    p, x.config.valeur, x.config.nb_interfaces, x.config.nb_endpoints, x.lus_config, x.config.attributs, nom_classe(x.config.classe_if));
            }
            Err(e) => {
                echecs += 1;
                match e {
                    Erreur::Completion(cc) => dire!(ecran::ROUGE, "NVXHCI1 periph port={} erreur=Completion({}) \"{}\"", p, cc, nom_cc(cc)),
                    _ => dire!(ecran::ROUGE, "NVXHCI1 periph port={} erreur={:?}", p, e),
                }
            }
        }
    }
    let an = c.anomalies;
    let sts = c.usbsts();
    dire!(ecran::BLANC, "NVXHCI1 anomalies hors_anneau={} orphelins={} inconnus={} usbsts={:#x} changements={:#x}",
        an.hors_anneau, an.orphelins, an.inconnus, sts, c.changements);
    let arret = c.arreter();
    dire!(ecran::BLANC, "NVXHCI1 arret={}", if arret.is_ok() { "ok" } else { "delai" });
    let ok = echecs == 0 && nops == 300 && an.hors_anneau == 0 && an.inconnus == 0 && sts & 0x1004 == 0 && arret.is_ok();
    dire!(if ok { ecran::VERT } else { ecran::ROUGE }, "NVXHCI1 verdict={} connectes={} enumeres={} echecs={}",
        if ok { "OK" } else { "ECHEC" }, connectes.count_ones(), enumeres, echecs);
    if arret.is_ok() {
        // Contrôleur arrêté : la réserve peut resservir après le reset.
        let mut hw = c.hw;
        hw.suivant = 0;
        essai::vivre(hw);
    }
    attendre_et_eteindre(tsc_par_us)
}

fn attendre_et_eteindre(tsc_par_us: u64) -> ! {
    dire!(ecran::GRIS, "NVXHCI1 fin extinction dans 5 s");
    let fin = tsc() + 5_000_000 * tsc_par_us;
    while tsc() < fin {
        core::hint::spin_loop();
    }
    eteindre()
}
