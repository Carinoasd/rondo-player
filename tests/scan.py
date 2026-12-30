"""用 Python 版掃描到指定的資料夾，供 rondo-tool compare 核對。用法：python tests/scan.py <資料夾> <音樂資料夾>..."""
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from rondo import library as lib  # noqa: E402

if __name__ == "__main__":
    data, roots = Path(sys.argv[1]), sys.argv[2:]
    (data / "covers").mkdir(parents=True, exist_ok=True)
    t = time.time()
    print(lib.scan(data / "library.db", data / "covers", roots), f"{time.time() - t:.1f} 秒")
