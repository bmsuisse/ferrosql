import { sizeByLabel } from '../meta';

interface SizeBySwitchProps {
  options: string[];
  value: string;
  onChange: (next: string) => void;
}

export function SizeBySwitch({ options, value, onChange }: SizeBySwitchProps) {
  return (
    <div className="size-seg" role="group" aria-label="Size by">
      <span className="size-seg-label">Size by</span>
      {options.map((opt) => {
        const active = opt === value;
        return (
          <button
            key={opt}
            type="button"
            className={`size-seg-btn${active ? ' is-on' : ''}`}
            aria-pressed={active}
            onClick={() => onChange(opt)}
          >
            {sizeByLabel(opt)}
          </button>
        );
      })}
    </div>
  );
}
