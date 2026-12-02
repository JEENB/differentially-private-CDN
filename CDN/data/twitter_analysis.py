import csv
import sys
from pathlib import Path


def analyze_twitter_trace(path: Path) -> None:
    """
    Print the number of unique ranks and total data points in a Twitter trace CSV.

    The CSV is expected to have a header row with a 'rank' column, like:
    timestamp, item_id, rank, size, next_access_vtime
    """
    if not path.is_file():
        raise FileNotFoundError(f"CSV file not found: {path}")

    total_rows = 0
    unique_ranks = set()

    with path.open(newline="") as f:
        reader = csv.DictReader(f)

        # Normalize header names: strip whitespace and leading '#'
        raw_fieldnames = reader.fieldnames or []
        normalized = {}
        for name in raw_fieldnames:
            cleaned = name.lstrip("#").strip()
            normalized[name] = cleaned

        # Try to find the column that corresponds to 'rank'
        rank_key = None
        for original, cleaned in normalized.items():
            if cleaned == "rank":
                rank_key = original
                break

        if rank_key is None:
            raise ValueError(
                f"rank column not found in header (normalized): {normalized}"
            )

        for row in reader:
            total_rows += 1
            # Convert to int if possible, otherwise keep as string
            rank_val = row[rank_key]
            try:
                rank_val = int(rank_val)
            except (TypeError, ValueError):
                pass
            unique_ranks.add(rank_val)

    print(f"Trace file: {path}")
    print(f"Number of data points (rows excluding header): {total_rows}")
    print(f"Number of unique ranks: {len(unique_ranks)}")


def main():
    # Default to the twitter_cluster52_rank.csv in the same data directory
    default_path = Path(__file__).with_name("twitter_cluster52_rank.csv")
    csv_path_str = sys.argv[1] if len(sys.argv) > 1 else str(default_path)
    analyze_twitter_trace(Path(csv_path_str))


if __name__ == "__main__":
    main()

