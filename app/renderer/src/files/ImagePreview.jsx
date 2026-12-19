import { useEffect, useState } from 'react';
import { Icon } from '../Icons.jsx';
import { Modal, useWindowKey } from '../ui.jsx';

const SAFE_IMAGE = /^data:image\/(?:png|jpe?g|gif|webp|bmp|svg\+xml|x-icon)[;,]/i;
const shortName = label => {
  const clean = String(label ?? '').replace(/\/+$/, '');
  return clean.split('/').pop() || clean;
};
const caption = (img, index) => shortName(img.label || img.alt || `Image ${index + 1}`);

export function ImagePreview({ src, alt = 'Image', onOpen }) {
  const [open, setOpen] = useState(false);
  const [failed, setFailed] = useState(false);
  useEffect(() => { setFailed(false); }, [src]);
  if (!SAFE_IMAGE.test(src ?? '')) return null;
  return <>
    {failed ? <span className="markdown-image-error" role="status">Could not load image: {alt}</span>
      : <button className="image-preview" title="View image" aria-label={`View image: ${alt}`} onClick={onOpen ?? (() => setOpen(true))}>
          <img src={src} alt={alt} onError={() => setFailed(true)} />
        </button>}
    {open && <Modal title={alt} width={1200} onClose={() => setOpen(false)}><div className="image-lightbox"><img src={src} alt={alt} /></div></Modal>}
  </>;
}

/** Compact thumbnail strip for one or many images viewed by the Agent, with a multi-image lightbox. */
export function ImageStrip({ images, maxVisible = 6, onOpenFile = null, onOpenPreview = null }) {
  const valid = (images ?? []).filter(img => SAFE_IMAGE.test(img?.src ?? ''));
  const count = valid.length;
  const [index, setIndex] = useState(null);
  const activeIndex = index === null ? -1 : Math.min(index, count - 1);
  const current = valid[activeIndex];
  const openAt = (e, i) => { e.stopPropagation(); onOpenPreview?.(); setIndex(i); };
  const move = step => setIndex(i => i == null ? null : (Math.min(i, count - 1) + step + count) % count);

  useWindowKey(e => {
    if (e.metaKey || e.ctrlKey || e.altKey || (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight')) return;
    const focused = document.activeElement;
    if (focused?.matches('input, textarea, select') || focused?.isContentEditable) return;
    e.preventDefault();
    move(e.key === 'ArrowLeft' ? -1 : 1);
  }, !!current && count > 1);

  if (!count) return null;
  const shown = valid.slice(0, maxVisible);
  const overflow = count - shown.length;
  const currentName = current ? caption(current, activeIndex) : '';
  const modalTitle = count > 1 ? `${activeIndex + 1} / ${count} · ${currentName}` : currentName;

  return <>
    <div className="tool-images" role="list" aria-label={count === 1 ? 'Viewed image' : `Viewed ${count} images`}>
      {shown.map((img, i) => {
        const cap = caption(img, i);
        return (
          <button key={i} type="button" role="listitem" className="tool-image-card"
            title={img.label || cap} aria-label={`View image: ${cap}`}
            onClick={e => openAt(e, i)}>
            <img src={img.src} alt={img.alt || cap} loading="lazy" />
            <span className="tool-image-cap">{cap}</span>
          </button>
        );
      })}
      {overflow > 0 && (
        <button type="button" className="tool-image-more"
          title={`View all ${count} images`} aria-label={`View ${overflow} more images`}
          onClick={e => openAt(e, maxVisible)}>
          +{overflow}
        </button>
      )}
    </div>
    {current && (
      <Modal title={modalTitle} width={1200} onClose={() => setIndex(null)}>
        <div className="image-lightbox-stage">
          {count > 1 && (
            <button type="button" className="image-lightbox-nav prev" aria-label="Previous image" onClick={() => move(-1)}>
              <Icon name="back" size={18} />
            </button>
          )}
          <div className="image-lightbox"><img src={current.src} alt={current.alt || currentName} /></div>
          {count > 1 && (
            <button type="button" className="image-lightbox-nav next" aria-label="Next image" onClick={() => move(1)}>
              <Icon name="chevronRight" size={18} />
            </button>
          )}
        </div>
        {(current.label || (onOpenFile && current.path) || count > 1) && (
          <div className="image-lightbox-foot">
            <div className="image-lightbox-meta">
              {current.label && <span className="image-lightbox-path" title={current.label}>{current.label}</span>}
              {onOpenFile && current.path && (
                <button type="button" className="step-open" onClick={() => { setIndex(null); onOpenFile(current.path); }}>
                  Open {shortName(current.path)}
                </button>
              )}
            </div>
            {count > 1 && (
              <div className="image-lightbox-thumbs">
                {valid.map((img, i) => (
                  <button key={i} type="button" className={`image-lightbox-thumb ${i === activeIndex ? 'active' : ''}`}
                    title={img.label || shortName(img.alt)} aria-label={`Show image ${i + 1}`}
                    onClick={() => setIndex(i)}>
                    <img src={img.src} alt="" />
                  </button>
                ))}
              </div>
            )}
          </div>
        )}
      </Modal>
    )}
  </>;
}
