// SPDX-License-Identifier: MIT
//! Oracle indépendant. NIC, IOMMU et RAM du stockage sont des objets du banc.
//! Le périphérique consomme la représentation en octets produite par le pilote.
use std::collections::BTreeMap;

/// Pages du modèle sans traduction. Aucun clonage de titre ni de tampon.
pub struct Reserve(BTreeMap<u64, Box<[u8; 4096]>>);

pub struct Bus {
    // IOVA -> droits et adresse physique. Les octets sont indexés
    // séparément par la PA entière, y compris au-delà de 4 Gio.
    pages: BTreeMap<u64, (u8, u64)>,
    ram: BTreeMap<u64, Box<[u8; 4096]>>,
    pub interne: [u8; 512],
    pub bme: bool,
    pub en_vol: usize,
    pub quarantaine: usize,
    terminal: bool,
    // Trace RAM indépendante des journaux du pilote. Les quatre dernières
    // mutations couvrent un pas TX+RX sérialisé avant rapprochement.
    // Tout retard supérieur ou débordement retire la preuve.
    rang: Option<u64>,
    mutations: std::collections::VecDeque<(u64, Vec<u8>)>,
    traduction: Option<std::rc::Rc<dyn Fn(u64) -> Option<(u64, u8)>>>,
}
impl Bus {
    pub fn nouveau(intel: bool) -> Self {
        Self::placer(intel, None).unwrap()
    }
    /// Sans plafond explicite, conserver le placement identité historique.
    /// Sinon répartir en descendant depuis le sommet, une page sur deux.
    pub fn placer(intel: bool, haut: Option<u64>) -> Option<Self> {
        if haut.is_some_and(|h| h % 4096 != 0) {
            return None;
        }
        let mut b = Self {
            ram: BTreeMap::new(),
            pages: BTreeMap::new(),
            interne: [0xd6; 512],
            bme: false,
            en_vol: 0,
            quarantaine: 0,
            terminal: false,
            rang: Some(0),
            mutations: Default::default(),
            traduction: None,
        };
        for (addr, n, perms) in [
            (0x1000, 1, if intel { 3 } else { 1 }),
            (0x2000, 1, if intel { 3 } else { 1 }),
            (0x3000, if intel { 0 } else { 1 }, 2),
            (0x10_0000, 128, 1),
            (0x20_0000, 128, 2),
        ] {
            for i in 0..n {
                let iova = addr + i * 4096;
                let pa = match haut {
                    None => iova,
                    Some(h) => h.checked_sub(4096 + (b.pages.len() as u64) * 8192)?,
                };
                if pa == 0
                    || b.pages.insert(iova, (perms, pa)).is_some()
                    || b.ram.insert(pa, Box::new([0; 4096])).is_some()
                {
                    return None;
                }
            }
        }
        Some(b)
    }
    /// Uniquement après retour du titre par le courtier. Conserver les
    /// allocations réelles du modèle, retirer les anciennes correspondances.
    pub fn reprendre_pages(&mut self, achevement: bool, invalidation: bool) -> Option<Reserve> {
        if self.terminal
            || self.bme
            || self.en_vol != 0
            || self.quarantaine != 0
            || self.pages.is_empty()
        {
            return None;
        }
        let ram = std::mem::take(&mut self.ram);
        if !self.retirer(achevement, invalidation) {
            self.ram = ram;
            return None;
        }
        self.terminal = true;
        Some(Reserve(ram))
    }

    pub fn avec_pages(intel: bool, haut: u64, mut r: Reserve) -> Result<Self, Reserve> {
        let Some(mut bus) = Self::placer(intel, Some(haut)) else {
            return Err(r);
        };
        if !bus.ram.keys().eq(r.0.keys()) {
            return Err(r);
        }
        for page in r.0.values_mut() {
            page.fill(0);
        }
        bus.ram = r.0;
        Ok(bus)
    }

    pub fn allocations(&self) -> Vec<(u64, usize)> {
        self.ram
            .iter()
            .map(|(&pa, p)| (pa, p.as_ptr() as usize))
            .collect()
    }

    pub fn cpu(&mut self, addr: u64, data: &[u8]) {
        let pa = self.pages[&(addr & !4095)].1;
        let page = self.ram.get_mut(&pa).unwrap();
        let k = (addr & 4095) as usize;
        page[k..k + data.len()].copy_from_slice(data);
        // cpu est aussi le passage unique des écritures de la NIC.
        if (0x1000..0x4000).contains(&addr) {
            self.rang = self.rang.and_then(|n| n.checked_add(1));
            if self.mutations.len() == 4 {
                self.mutations.pop_front();
            }
            self.mutations.push_back((addr, data.to_vec()));
        }
    }
    pub fn rang_anneaux(&self) -> Option<u64> {
        self.rang
    }
    pub fn mutation(&self, rang: u64) -> Option<(u64, &[u8])> {
        let recul = usize::try_from(self.rang?.checked_sub(rang)?).ok()?;
        let i = self.mutations.len().checked_sub(recul.checked_add(1)?)?;
        let (a, v) = self.mutations.get(i)?;
        Some((*a, v))
    }
    pub fn copie(&self, addr: u64, n: usize) -> Vec<u8> {
        let k = (addr & 4095) as usize;
        self.ram[&self.pages[&(addr & !4095)].1][k..k + n].to_vec()
    }
    /// Lier le chemin DMA du modèle aux pages installées. La carte privée
    /// sert au rangement de la RAM. Une divergence refuse le transfert.
    pub fn lier_traduction(
        &mut self,
        lecture: std::rc::Rc<dyn Fn(u64) -> Option<(u64, u8)>>,
    ) -> Option<()> {
        if self.bme
            || self.terminal
            || self.traduction.is_some()
            || !self.placement().all(|(a, r, d)| lecture(a) == Some((r, d)))
        {
            return None;
        }
        self.traduction = Some(lecture);
        Some(())
    }
    pub fn dma(&self, addr: u64, n: usize, dir: u8) -> bool {
        self.bme
            && self.quarantaine == 0
            && matches!(dir, 1..=3)
            && n > 0
            && addr.checked_add(n as u64 - 1).is_some_and(|fin| {
                (addr / 4096..=fin / 4096).all(|p| {
                    self.pages.get(&(p * 4096)).is_some_and(|m| {
                        m.0 & dir == dir
                            && self.ram.contains_key(&m.1)
                            && self
                                .traduction
                                .as_ref()
                                .is_none_or(|l| l(p * 4096) == Some((m.1, m.0)))
                    })
                })
            })
    }
    /// Perte définitive de la garde. Cette décision du courtier ne peut
    /// pas être annulée par des acquittements tardifs du bus.
    pub fn isoler(&mut self) {
        self.terminal = true;
        self.bme = false;
        self.quarantaine = self.pages.len();
    }
    /// Une attente de drainage seule peut encore être soldée si le même
    /// propriétaire garde le contrôle et observe ensuite les deux fins.
    pub fn retirer(&mut self, achevement: bool, invalidation: bool) -> bool {
        self.bme = false;
        if self.terminal || self.en_vol != 0 || !achevement || !invalidation {
            self.quarantaine = self.pages.len();
            return false;
        }
        self.pages.clear();
        self.ram.clear();
        self.quarantaine = 0;
        true
    }
}

// Le même modèle peut consommer directement les cadres du registre
// privilégié du banc hôte. Ces opérations du périphérique simulé sont
// exécutées hors de la section critique de l'unité.
pub trait MemoireNic {
    fn dma(&self, adresse: u64, n: usize, sens: u8) -> bool;
    fn copie(&self, adresse: u64, n: usize) -> Vec<u8>;
    fn cpu(&mut self, adresse: u64, contenu: &[u8]);
}
impl MemoireNic for Bus {
    fn dma(&self, adresse: u64, n: usize, sens: u8) -> bool {
        Bus::dma(self, adresse, n, sens)
    }
    fn copie(&self, adresse: u64, n: usize) -> Vec<u8> {
        Bus::copie(self, adresse, n)
    }
    fn cpu(&mut self, adresse: u64, contenu: &[u8]) {
        Bus::cpu(self, adresse, contenu)
    }
}

pub struct Nic {
    pub intel: bool,
    regs: BTreeMap<u16, u32>,
    charge: Option<[u32; 9]>,
    pub cause: u32,
    tx: u8,
    rx: u8,
    pub acquits: usize,
    // Observateur du modèle, indépendant des curseurs et déclarations du pilote.
    // Les tours complets ne sont pas un champ du descripteur matériel.
    fins: [u64; 2],
    publications: [Option<u64>; 2],
}
impl Nic {
    pub fn nouveau(intel: bool) -> Self {
        Self {
            intel,
            regs: BTreeMap::new(),
            charge: None,
            cause: 0,
            tx: 0,
            rx: 0,
            acquits: 0,
            fins: [0; 2],
            publications: [Some(0); 2],
        }
    }
    pub fn ecrire(&mut self, off: u16, bits: u8, val: u32) {
        let size = if !self.intel && [0x15e0, 0x15f2].contains(&off) {
            16
        } else {
            32
        };
        assert_eq!(size, bits, "largeur registre {off:x}");
        if self.intel {
            assert!(
                [
                    0x3800, 0x3804, 0x3808, 0x3810, 0x3818, 0x2800, 0x2804, 0x2808, 0x2810, 0x2818
                ]
                .contains(&off)
            );
        } else {
            assert!(
                [
                    0x1544, 0x1580, 0x1584, 0x1540, 0x1550, 0x1560, 0x1564, 0x1568, 0x1578, 0x1534,
                    0x15e0, 0x15f2, 0x1600
                ]
                .contains(&off)
            );
            if off == 0x1600 {
                assert_eq!(val & !self.cause, 0);
                self.cause &= !val;
                self.acquits += 1;
            }
        }
        if let Some(i) = self.producteurs().iter().position(|&o| o == off) {
            self.publications[i] = self.publications[i].and_then(|n| n.checked_add(1));
        }
        // L'impulsion ALX fige les neuf paramètres présents à cet instant.
        // Une relecture de 1534 ne prouverait pas la prise en compte du lot.
        if !self.intel && off == 0x1534 {
            self.charge = None;
            if val == 1 {
                let mut image = [0; 9];
                for (v, o) in image.iter_mut().zip([
                    0x1544, 0x1580, 0x1584, 0x1540, 0x1550, 0x1560, 0x1564, 0x1568, 0x1578,
                ]) {
                    let Some(&x) = self.regs.get(&o) else { return };
                    *v = x;
                }
                self.charge = Some(image);
            }
        }
        self.regs.insert(off, val);
    }
    pub fn configuration_lue(&self, off: u16) -> Option<u32> {
        (off != 0x1534)
            .then(|| self.regs.get(&off).copied())
            .flatten()
    }
    pub fn charge_alx(&self) -> Option<[u32; 9]> {
        self.charge
    }
    pub fn bases_valides(&self) -> bool {
        let required: &[(u16, u32)] = if self.intel {
            &[
                (0x3800, 0x1000),
                (0x3804, 0),
                (0x3808, 4096),
                (0x2800, 0x2000),
                (0x2804, 0),
                (0x2808, 4096),
                (0x3810, 0),
                (0x2810, 0),
            ]
        } else {
            &[
                (0x1544, 0),
                (0x1580, 0x1000),
                (0x1584, 256),
                (0x1540, 0),
                (0x1550, 0x2000),
                (0x1560, 256),
                (0x1564, 2048),
                (0x1568, 0x3000),
                (0x1578, 256),
                (0x1534, 1),
            ]
        };
        required.iter().all(|(k, v)| self.regs.get(k) == Some(v))
            && (self.intel || self.charge == Some(core::array::from_fn(|i| required[i].1)))
    }
    pub fn transmettre(&mut self, b: &mut impl MemoireNic) -> Vec<u8> {
        let base = if self.intel { 0x3800 } else { 0x1580 };
        let tail = if self.intel { 0x3818 } else { 0x15f2 };
        assert_ne!(self.regs[&tail], u32::from(self.tx));
        let ptr = u64::from(self.regs[&base]) + 16 * u64::from(self.tx);
        assert!(b.dma(ptr, 16, 1));
        let desc = b.copie(ptr, 16);
        let (addr, len) = if self.intel {
            assert_eq!(desc[11], 11);
            assert_eq!(desc[12], 0);
            (
                u64::from_le_bytes(desc[..8].try_into().unwrap()),
                u16::from_le_bytes([desc[8], desc[9]]),
            )
        } else {
            assert_eq!(u32::from_le_bytes(desc[4..8].try_into().unwrap()), 1 << 31);
            (
                u64::from_le_bytes(desc[8..].try_into().unwrap()),
                u16::from_le_bytes([desc[0], desc[1]]),
            )
        };
        assert!(b.dma(addr, len as usize, 1));
        if self.intel {
            assert!(b.dma(ptr + 12, 1, 2));
            b.cpu(ptr + 12, &[1]);
            self.cause |= 1;
        } else {
            self.cause |= 0x8000;
        }
        self.fins[0] = self.fins[0].checked_add(1).expect("rang TX du modèle");
        self.tx = self.tx.wrapping_add(1);
        b.copie(addr, len as usize)
    }
    pub fn injecter(&mut self, b: &mut impl MemoireNic, data: &[u8]) -> [u8; 16] {
        let (base, t, step) = if self.intel {
            (0x2800, 0x2818, 16)
        } else {
            (0x1550, 0x15e0, 8)
        };
        let ptr = u64::from(self.regs[&base]) + step * u64::from(self.rx);
        let next = self.rx.wrapping_add(1);
        assert_eq!(
            self.regs[&t],
            u32::from(if self.intel { self.rx } else { next })
        );
        assert!(b.dma(ptr, step as usize, 1));
        let addr = u64::from_le_bytes(b.copie(ptr, 8).try_into().unwrap());
        assert!(b.dma(addr, data.len(), 2));
        b.cpu(addr, data);
        let mut d = [0u8; 16];
        let dest = if self.intel {
            self.cause |= 0x80;
            d[8] = 3;
            d[12..14].copy_from_slice(&(data.len() as u16).to_le_bytes());
            ptr
        } else {
            self.cause |= 0x10000;
            let r = 1 + (u32::from(self.rx) << 4);
            d[..4].copy_from_slice(&(r << 16).to_le_bytes());
            d[12..].copy_from_slice(&(0x80000000 + (data.len() as u32 + 4)).to_le_bytes());
            u64::from(self.regs[&0x1568]) + 16 * u64::from(self.rx)
        };
        assert!(b.dma(dest, 16, 2));
        b.cpu(dest, &d);
        self.fins[1] = self.fins[1].checked_add(1).expect("rang RX du modèle");
        self.rx = next;
        d
    }
    pub fn icr(&mut self) -> u32 {
        if self.intel {
            self.acquits += 1;
            std::mem::take(&mut self.cause)
        } else {
            self.cause
        }
    }
}

impl Bus {
    pub fn placement(&self) -> impl Iterator<Item = (u64, u64, u8)> + '_ {
        self.pages.iter().map(|(&a, &(d, r))| (a, r, d))
    }
    /// Lecture du modèle indépendant, sans reconstruire le résultat à partir
    /// de la carte annoncée par le pilote.
    pub fn traductions(&self) -> impl Iterator<Item = (u64, u8)> + '_ {
        self.pages
            .iter()
            .map(|(&addr, (droits, _))| (addr, *droits))
    }
}
impl Nic {
    fn producteurs(&self) -> [u16; 2] {
        if self.intel {
            [0x3818, 0x2818]
        } else {
            [0x15f2, 0x15e0]
        }
    }
    // Une sonnette ALX jamais publiée reste distincte d'un indice revenu
    // à zéro. TGP écrit les deux zéros de configuration avant tout trafic.
    pub fn files_observees(&self) -> Option<([u64; 2], [u8; 2], [(u64, Option<u32>); 2])> {
        let [t, r] = self.producteurs();
        Some((
            self.fins,
            [self.tx, self.rx],
            [
                (self.publications[0]?, self.regs.get(&t).copied()),
                (self.publications[1]?, self.regs.get(&r).copied()),
            ],
        ))
    }
    pub fn observer(&self) -> Option<([u64; 2], [u8; 2], [u8; 2])> {
        let [t, r] = self.producteurs();
        Some((
            self.fins,
            [self.tx, self.rx],
            [
                u8::try_from(*self.regs.get(&t)?).ok()?,
                u8::try_from(*self.regs.get(&r)?).ok()?,
            ],
        ))
    }

    pub fn consommateur_alx(&self) -> u16 {
        assert!(!self.intel);
        u16::from(self.tx)
    }
}

#[cfg(test)]
#[test]
fn origine_et_lacunes_des_anneaux() {
    let mut bus = Bus::nouveau(false);
    assert_eq!(bus.rang_anneaux(), Some(0));
    for n in 1..=5u8 {
        bus.cpu(0x2000, &[n]);
    }
    assert_eq!(bus.mutation(1), None);
    assert_eq!(bus.mutation(2), Some((0x2000, &[2u8][..])));
    assert_eq!(bus.mutation(6), None);
    bus.rang = Some(u64::MAX);
    bus.cpu(0x2000, &[0]);
    assert_eq!(bus.rang_anneaux(), None);
    assert_eq!(bus.mutation(5), None);
    let mut nic = Nic::nouveau(false);
    assert_eq!(nic.files_observees().unwrap().2[0], (0, None));
    nic.ecrire(0x15f2, 16, 0);
    assert_eq!(nic.files_observees().unwrap().2[0], (1, Some(0)));
    nic.publications[0] = Some(u64::MAX);
    nic.ecrire(0x15f2, 16, 0);
    assert!(nic.files_observees().is_none());
}
