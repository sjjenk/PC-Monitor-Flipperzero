// Throwaway sustained D3D11 compute load for the M2 ADLX load gate (NOT shipped tooling).
//
// Plain P/Invoke against d3d11.dll + d3dcompiler_47.dll, no SDK needed (csc.exe from the
// .NET Framework is the only compiler on this host). DXGI factory creation is broken on this
// machine (E_NOINTERFACE), so the adapter cannot be chosen by LUID: the caller sets a per-exe
// GpuPreference in HKCU\Software\Microsoft\DirectX\UserGpuPreferences and the PROOF of which
// adapter ran is made independently (PDH "GPU Engine" per pid + ADLX response).
//
//   gpuload.exe <seconds> [dispatches-per-batch]
using System;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

static class GpuLoad
{
    [DllImport("d3d11.dll")]
    static extern int D3D11CreateDevice(IntPtr adapter, uint driverType, IntPtr software, uint flags,
        IntPtr featureLevels, uint nLevels, uint sdk, out IntPtr device, out uint featureLevel, out IntPtr context);

    [DllImport("d3dcompiler_47.dll")]
    static extern int D3DCompile(byte[] src, UIntPtr size, string name, IntPtr defines, IntPtr include,
        string entry, string target, uint f1, uint f2, out IntPtr code, out IntPtr errors);

    [StructLayout(LayoutKind.Sequential)]
    struct BufferDesc { public uint ByteWidth, Usage, BindFlags, CpuAccess, MiscFlags, StructureByteStride; }

    [StructLayout(LayoutKind.Sequential)]
    struct UavDesc { public uint Format, ViewDimension, FirstElement, NumElements, Flags; }

    [StructLayout(LayoutKind.Sequential)]
    struct QueryDesc { public uint Query, MiscFlags; }

    // ---- vtable plumbing ------------------------------------------------------------------
    static IntPtr Slot(IntPtr obj, int index)
    {
        IntPtr vtbl = Marshal.ReadIntPtr(obj);
        return Marshal.ReadIntPtr(vtbl, index * IntPtr.Size);
    }
    static T Fn<T>(IntPtr obj, int index) where T : class
    {
        return Marshal.GetDelegateForFunctionPointer(Slot(obj, index), typeof(T)) as T;
    }

    delegate int CreateBufferFn(IntPtr self, ref BufferDesc d, IntPtr init, out IntPtr buf);
    delegate int CreateUavFn(IntPtr self, IntPtr res, ref UavDesc d, out IntPtr uav);
    delegate int CreateCsFn(IntPtr self, IntPtr code, UIntPtr len, IntPtr linkage, out IntPtr cs);
    delegate int CreateQueryFn(IntPtr self, ref QueryDesc d, out IntPtr q);
    delegate void CsSetShaderFn(IntPtr self, IntPtr cs, IntPtr inst, uint n);
    delegate void CsSetUavsFn(IntPtr self, uint start, uint n, IntPtr[] uavs, IntPtr counts);
    delegate void DispatchFn(IntPtr self, uint x, uint y, uint z);
    delegate void EndFn(IntPtr self, IntPtr asyncObj);
    delegate int GetDataFn(IntPtr self, IntPtr asyncObj, IntPtr data, uint size, uint flags);
    delegate void FlushFn(IntPtr self);
    delegate IntPtr BlobPtrFn(IntPtr self);
    delegate UIntPtr BlobSizeFn(IntPtr self);

    const string Hlsl = @"
RWStructuredBuffer<float> o : register(u0);
[numthreads(256,1,1)]
void main(uint3 id : SV_DispatchThreadID)
{
    float x = id.x * 0.001f + 1.0f;
    [loop] for (int i = 0; i < 4000; i++) { x = sin(x) * cos(x) + x * 0.9999f; }
    o[id.x] = x;
}";

    static int Main(string[] args)
    {
        double seconds = args.Length > 0 ? double.Parse(args[0]) : 20.0;
        uint batch = args.Length > 1 ? uint.Parse(args[1]) : 4u;
        Console.WriteLine("pid={0} seconds={1} batch={2}", Process.GetCurrentProcess().Id, seconds, batch);

        IntPtr dev, ctx; uint fl;
        int hr = D3D11CreateDevice(IntPtr.Zero, 1 /*HARDWARE*/, IntPtr.Zero, 0, IntPtr.Zero, 0, 7, out dev, out fl, out ctx);
        Console.WriteLine("D3D11CreateDevice hr=0x{0:X8} featureLevel=0x{1:X}", hr, fl);
        if (hr < 0) return 2;

        byte[] src = Encoding.ASCII.GetBytes(Hlsl);
        IntPtr code, err;
        hr = D3DCompile(src, (UIntPtr)src.Length, "load.hlsl", IntPtr.Zero, IntPtr.Zero, "main", "cs_5_0", 0, 0, out code, out err);
        if (hr < 0)
        {
            if (err != IntPtr.Zero)
            {
                IntPtr p = Fn<BlobPtrFn>(err, 3)(err);
                int n = (int)Fn<BlobSizeFn>(err, 4)(err);
                Console.WriteLine("HLSL error: " + Marshal.PtrToStringAnsi(p, n));
            }
            Console.WriteLine("D3DCompile hr=0x{0:X8}", hr);
            return 3;
        }
        IntPtr bc = Fn<BlobPtrFn>(code, 3)(code);
        UIntPtr bcLen = Fn<BlobSizeFn>(code, 4)(code);

        IntPtr cs;
        hr = Fn<CreateCsFn>(dev, 18)(dev, bc, bcLen, IntPtr.Zero, out cs);
        if (hr < 0) { Console.WriteLine("CreateComputeShader hr=0x{0:X8}", hr); return 4; }

        // 256 * 256 = 65,536 threads per dispatch: short enough that no single dispatch can
        // approach the 2 s TDR window even on the integrated adapter; load comes from batches.
        const uint groups = 256;
        BufferDesc bd = new BufferDesc();
        bd.ByteWidth = groups * 256 * 4; bd.Usage = 0; bd.BindFlags = 0x80 /*UAV*/;
        bd.MiscFlags = 0x40 /*STRUCTURED*/; bd.StructureByteStride = 4;
        IntPtr buf;
        hr = Fn<CreateBufferFn>(dev, 3)(dev, ref bd, IntPtr.Zero, out buf);
        if (hr < 0) { Console.WriteLine("CreateBuffer hr=0x{0:X8}", hr); return 5; }

        UavDesc ud = new UavDesc();
        ud.Format = 0; ud.ViewDimension = 1 /*BUFFER*/; ud.FirstElement = 0; ud.NumElements = groups * 256; ud.Flags = 0;
        IntPtr uav;
        hr = Fn<CreateUavFn>(dev, 8)(dev, buf, ref ud, out uav);
        if (hr < 0) { Console.WriteLine("CreateUAV hr=0x{0:X8}", hr); return 6; }

        // D3D11_QUERY_EVENT == 0 (2 is TIMESTAMP, which needs an 8-byte read -> E_INVALIDARG).
        QueryDesc qd = new QueryDesc(); qd.Query = 0;
        IntPtr q;
        hr = Fn<CreateQueryFn>(dev, 24)(dev, ref qd, out q);
        if (hr < 0) { Console.WriteLine("CreateQuery hr=0x{0:X8}", hr); return 7; }

        CsSetShaderFn setCs = Fn<CsSetShaderFn>(ctx, 69);
        CsSetUavsFn setUav = Fn<CsSetUavsFn>(ctx, 68);
        DispatchFn dispatch = Fn<DispatchFn>(ctx, 41);
        EndFn end = Fn<EndFn>(ctx, 28);
        GetDataFn getData = Fn<GetDataFn>(ctx, 29);
        FlushFn flush = Fn<FlushFn>(ctx, 111);

        setCs(ctx, cs, IntPtr.Zero, 0);
        // pUAVInitialCounts must be NULL or a real UINT array: (UINT*)-1 is dereferenced and
        // faults (attempt 1 of the load gate died with an AccessViolation exactly here).
        setUav(ctx, 0, 1, new IntPtr[] { uav }, IntPtr.Zero);

        IntPtr scratch = Marshal.AllocHGlobal(16);
        Stopwatch total = Stopwatch.StartNew();
        long batches = 0; double lastReport = 0, busyMs = 0;
        while (total.Elapsed.TotalSeconds < seconds)
        {
            Stopwatch one = Stopwatch.StartNew();
            for (uint i = 0; i < batch; i++) dispatch(ctx, groups, 1, 1);
            end(ctx, q);
            flush(ctx);
            // Wait for the GPU to finish this batch so the queue never grows without bound.
            int gd;
            while ((gd = getData(ctx, q, scratch, 4, 0)) != 0)
            {
                // S_FALSE (1) = not finished yet; anything negative is a real failure
                // (e.g. DXGI_ERROR_DEVICE_REMOVED after a TDR) and must be reported, not spun on.
                if (gd < 0) { Console.WriteLine("GetData failed hr=0x{0:X8} after {1} batches", gd, batches); return 8; }
                Thread.Sleep(0);
                if (total.Elapsed.TotalSeconds > seconds + 15) { Console.WriteLine("GetData timeout, last hr={0}", gd); return 9; }
            }
            busyMs += one.Elapsed.TotalMilliseconds;
            batches++;
            if (total.Elapsed.TotalSeconds - lastReport >= 1.0)
            {
                lastReport = total.Elapsed.TotalSeconds;
                Console.WriteLine("t={0:F1}s batches={1} lastBatchMs={2:F1}", lastReport, batches, one.Elapsed.TotalMilliseconds);
            }
        }
        Console.WriteLine("done batches={0} wall={1:F2}s gpu-wait={2:F2}s", batches, total.Elapsed.TotalSeconds, busyMs / 1000.0);
        return 0;
    }
}
