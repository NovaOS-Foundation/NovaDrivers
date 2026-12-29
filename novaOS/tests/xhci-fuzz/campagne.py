#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Longue campagne : relance chaque cible sans fin, garde les défauts et tient le compte des
heures sans défaut. Tout reste sur le disque ; rien n'est demandé.

campagne.py BANC DOSSIER --end 2027-01-02T15:00 [--jobs 12]

DOSSIER/etat.json : l'état à la minute. DOSSIER/journal.txt : une ligne par fait.
DOSSIER/defauts/CIBLE/ : les entrées fautives, à rejouer avec `rejouer --cible CIBLE FICHIER`.
"""
import argparse, collections, datetime as dt, hashlib, json, os, pathlib, platform, re, shutil, signal, subprocess, sys, time

p = argparse.ArgumentParser()
p.add_argument("banc", type=pathlib.Path)
p.add_argument("dossier", type=pathlib.Path)
p.add_argument("--end", required=True, type=dt.datetime.fromisoformat, help="heure locale de fin")
p.add_argument("--jobs", type=int, default=12)
p.add_argument("--round", type=int, default=3600, help="secondes par tour")
a = p.parse_args()

TRIPLET = {"Darwin": "aarch64-apple-darwin", "Linux": "x86_64-unknown-linux-gnu"}[platform.system()]
# La pile entière d'abord ; la mémoire vérifiée (asan) coûte dix fois plus, un processus suffit.
PART = [("nu", "pilote"), ("nu", "controleur"), ("asan", "pilote"), ("nu", "noyau"), ("nu", "pilote"), ("nu", "stockage"),
        ("nu", "pilote"), ("asan", "controleur"), ("nu", "pilote"), ("nu", "descripteurs"), ("nu", "pilote"), ("nu", "pilote")]
postes = [PART[i] if i < len(PART) else ("nu", "pilote") for i in range(a.jobs)]
fin = a.end.timestamp()
d = a.dossier.resolve()
(d / "journaux").mkdir(parents=True, exist_ok=True)

def dire(t):
    ligne = f"{dt.datetime.now():%d/%m %H:%M:%S} {t}"
    print(ligne, flush=True)
    with (d / "journal.txt").open("a") as f:
        f.write(ligne + "\n")

debut = time.time()
essais = collections.Counter()
defauts = {}            # signature -> nombre
dernier = debut         # dernier défaut, ou départ
enfants = {}            # poste -> (processus, journal, départ)
echecs = collections.Counter()
arret = False

def arreter(*_):
    global arret
    arret = True
signal.signal(signal.SIGTERM, arreter)
signal.signal(signal.SIGINT, arreter)
signal.signal(signal.SIGHUP, signal.SIG_IGN)

def lancer(i):
    v, c = postes[i]
    corpus, sortie = d / "corpus" / c, d / "defauts" / c
    corpus.mkdir(parents=True, exist_ok=True)
    sortie.mkdir(parents=True, exist_ok=True)
    # Un tour relit d'abord tout son corpus : plus long quand la mémoire est vérifiée.
    reste = max(5, min(a.round * (4 if v == "asan" else 1), int(fin - time.time())))
    journal = d / "journaux" / f"{i:02}-{v}-{c}.txt"
    cmd = [str(a.banc.resolve() / "programmes" / v / c), str(corpus), f"-max_total_time={reste}", "-max_len=1000", "-len_control=0", "-reload=1",
           "-timeout=120", "-rss_limit_mb=4000", "-print_final_stats=1", "-verbosity=1", f"-artifact_prefix={sortie}/"]
    f = journal.open("w")
    enfants[i] = (subprocess.Popen(cmd, stdout=f, stderr=f, stdin=subprocess.DEVNULL, cwd=d, env={**os.environ, "ASAN_OPTIONS": "detect_leaks=0"}), journal, time.time())
    f.close()

def relever(i):
    """Fin d'un tour : compte ses essais, garde son défaut s'il en a un."""
    global dernier
    pr, journal, t0 = enfants.pop(i)
    v, c = postes[i]
    texte = journal.read_text(errors="replace")
    m = re.findall(r"stat::number_of_executed_units:\s*(\d+)", texte) or re.findall(r"^#(\d+)", texte, re.M)
    essais[c] += int(m[-1]) if m else 0
    if pr.returncode == 0 or arret:
        return
    m = re.search(r"panicked at ([^\n]*)\n([^\n]*)", texte)
    genre = f"{m[1]} {m[2]}" if m else (re.search(r"SUMMARY: ([^\n]*)", texte) or [0, f"code {pr.returncode}"])[1]
    genre = re.sub(r"\b0x[0-9a-f]+|\d{5,}", "N", genre)
    s = f"{c} : {genre}"
    defauts[s] = defauts.get(s, 0) + 1
    dernier = time.time()
    if defauts[s] <= 5:
        n = hashlib.sha1(s.encode()).hexdigest()[:8]
        shutil.copyfile(journal, d / "defauts" / f"{n}-{defauts[s]}-{v}-{c}.txt")
        dire(f"DEFAUT {n} {s}")
    fichier = re.search(r"Test unit written to (\S+)", texte)
    if defauts[s] > 20 and fichier:
        pathlib.Path(fichier[1]).unlink(missing_ok=True)
    # Un programme qui tombe dès le départ ne doit pas tourner en boucle.
    echecs[i] = echecs[i] + 1 if time.time() - t0 < 20 else 0

def ecrire_etat():
    en_cours = collections.Counter()
    for i, (_, journal, _) in enfants.items():
        m = re.findall(r"^#(\d+)", journal.read_text(errors="replace")[-4000:], re.M)
        en_cours[postes[i][1]] += int(m[-1]) if m else 0
    e = {"heure": f"{dt.datetime.now():%d/%m %H:%M:%S}", "pid": os.getpid(), "heures": round((time.time() - debut) / 3600, 2),
         "heures_sans_defaut": round((time.time() - dernier) / 3600, 2), "essais": dict(essais + en_cours), "defauts": defauts,
         "corpus": {c.name: sum(1 for _ in c.iterdir()) for c in sorted((d / "corpus").iterdir())}, "processus": len(enfants)}
    t = d / "etat.json.tmp"
    t.write_text(json.dumps(e, ensure_ascii=False, indent=1))
    t.replace(d / "etat.json")
    return e

# Départ : les cas déjà rencontrés et des entrées surtout honnêtes.
ici = pathlib.Path(__file__).resolve().parent
for c in ("pilote", "controleur", "noyau"):
    if not (d / "corpus" / c).exists():
        subprocess.run([sys.executable, ici / "graines.py", d / "corpus" / c], check=True)
        for f in (ici / "entrees").iterdir():
            shutil.copyfile(f, d / "corpus" / c / f.name)
dire(f"DEBUT pid={os.getpid()} postes={len(postes)} fin={a.end:%d/%m %H:%M}")
heure = 0
while not arret and time.time() < fin - 5:
    for i in range(len(postes)):
        if i in enfants and enfants[i][0].poll() is not None:
            relever(i)
        if i not in enfants:
            if echecs[i] and time.time() % 60 > 2:   # une relance par minute au plus après un échec immédiat
                continue
            lancer(i)
    e = ecrire_etat()
    if time.time() - debut >= heure * 3600:
        heure += 1
        dire(f"{e['heures']} h, {sum(e['essais'].values())} essais, {e['heures_sans_defaut']} h sans défaut, corpus {e['corpus']}")
    for _ in range(20):
        if arret:
            break
        time.sleep(1)
for pr, *_ in enfants.values():
    if arret:
        pr.send_signal(signal.SIGINT)
for i in list(enfants):
    try:
        enfants[i][0].wait(60)
    except subprocess.TimeoutExpired:
        enfants[i][0].kill()
        enfants[i][0].wait()
    relever(i)
e = ecrire_etat()
dire(f"FIN {'demandée' if arret else 'prévue'} : {json.dumps(e, ensure_ascii=False)}")
sys.exit(1 if defauts else 0)
