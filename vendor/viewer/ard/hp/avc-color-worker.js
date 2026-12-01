let canvas, context;

self.onmessage = ({data:{frame, sequence}}) => {
    let output;
    try {
        if (!canvas || canvas.width !== frame.displayWidth || canvas.height !== frame.displayHeight) {
            canvas = new OffscreenCanvas(frame.displayWidth, frame.displayHeight);
            context = canvas.getContext('2d', {alpha:false, willReadFrequently:true, colorSpace:'srgb'});
        }
        if (!context) throw new Error('2D context unavailable');
        context.drawImage(frame, 0, 0);
        output = new VideoFrame(canvas, {timestamp:frame.timestamp});
        const color = output.colorSpace;
        if (color.primaries !== 'bt709' || color.transfer !== 'iec61966-2-1' ||
            color.matrix !== 'rgb' || color.fullRange !== true) throw new Error('sRGB output unavailable');
        self.postMessage({frame:output, sequence}, [output]);
    } catch (_) {
        output?.close();
        self.postMessage({sequence});
    } finally {
        frame.close();
    }
};
