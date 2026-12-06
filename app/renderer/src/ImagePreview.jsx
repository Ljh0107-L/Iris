import { useEffect, useState } from 'react';
import { Icon } from './Icons.jsx';
import { Modal } from './ui.jsx';

const SAFE_IMAGE = /^data:image\/(?:png|jpe?g|gif|webp|bmp|svg\+xml|x-icon)[;,]/i;
const shortName = label => {
  const clean = String(label ?? '').replace(/\/+$/, '');
  return clean.split('/').pop() || clean;
};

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
  const [index, setIndex] = useState(null);
  const activeIndex = index !== null && valid.length > 0 ? Math.min(index, valid.length - 1) : null;
  const open = activeIndex !== null && valid[activeIndex];
  const openAt = i => { onOpenPreview?.(); setIndex(i); };

  useEffect(() => {
    if (!open || valid.length <= 1) return;
    const onKey = e => {
      if (e.metaKey || e.ctrlKey || e.altKey) return;
      const tag = document.activeElement?.tagName;
      if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || document.activeElement?.isContentEditable) return;
      if (e.key === 'ArrowLeft') { e.preventDefault(); setIndex(i => (i == null ? null : (Math.min(i, valid.length - 1) - 1 + valid.length) % valid.length)); }
      else if (e.key === 'ArrowRight') { e.preventDefault(); setIndex(i => (i == null ? null : (Math.min(i, valid.length - 1) + 1) % valid.length)); }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [open, valid.length]);

  if (!valid.length) return null;
  const shown = valid.slice(0, maxVisible);
  const overflow = valid.length - shown.length;
  const current = open ? valid[activeIndex] : null;
  const currentName = current ? shortName(current.label || current.alt || `Image ${activeIndex + 1}`) : '';
  const modalTitle = current
    ? (valid.length > 1 ? `${activeIndex + 1} / ${valid.length} · ${currentName}` : currentName)
    : '';

  return <>
    <div className="tool-images" role="list" aria-label={valid.length === 1 ? 'Viewed image' : `Viewed ${valid.length} images`}>
      {shown.map((img, i) => {
        const cap = shortName(img.label || img.alt || `Image ${i + 1}`);
        return (
          <button key={i} type="button" role="listitem" className="tool-image-card"
            title={img.label || cap} aria-label={`View image: ${cap}`}
            onClick={e => { e.stopPropagation(); openAt(i); }}>
            <img src={img.src} alt={img.alt || cap} loading="lazy" />
            <span className="tool-image-cap">{cap}</span>
          </button>
        );
      })}
      {overflow > 0 && (
        <button type="button" className="tool-image-more"
          title={`View all ${valid.length} images`} aria-label={`View ${overflow} more images`}
          onClick={e => { e.stopPropagation(); openAt(maxVisible); }}>
          +{overflow}
        </button>
      )}
    </div>
    {current && (
      <Modal title={modalTitle} width={1200} onClose={() => setIndex(null)}>
        <div className="image-lightbox-stage">
          {valid.length > 1 && (
            <button type="button" className="image-lightbox-nav prev" aria-label="Previous image"
              onClick={() => setIndex(i => (Math.min(i ?? 0, valid.length - 1) - 1 + valid.length) % valid.length)}>
              <Icon name="back" size={18} />
            </button>
          )}
          <div className="image-lightbox"><img src={current.src} alt={current.alt || currentName} /></div>
          {valid.length > 1 && (
            <button type="button" className="image-lightbox-nav next" aria-label="Next image"
              onClick={() => setIndex(i => (Math.min(i ?? 0, valid.length - 1) + 1) % valid.length)}>
              <Icon name="chevronRight" size={18} />
            </button>
          )}
        </div>
        {(current.label || (onOpenFile && current.path) || valid.length > 1) && (
          <div className="image-lightbox-foot">
            <div className="image-lightbox-meta">
              {current.label && <span className="image-lightbox-path" title={current.label}>{current.label}</span>}
              {onOpenFile && current.path && (
                <button type="button" className="step-open" onClick={() => { setIndex(null); onOpenFile(current.path); }}>
                  Open {shortName(current.path)}
                </button>
              )}
            </div>
            {valid.length > 1 && (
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
