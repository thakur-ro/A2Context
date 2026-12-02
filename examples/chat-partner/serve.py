"""Run the optional model partner from a source checkout."""
from pathlib import Path
import sys

sys.path.insert(0,str(Path(__file__).resolve().parents[2]/"integrations/ambient/src"))
from a2context_ambient.gateway import main

if __name__ == "__main__":
    main(ambient_default=False)
