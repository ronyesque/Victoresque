use super::*;
use std::mem::ManuallyDrop;
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D::{Fxc::D3DCompile, ID3DBlob};
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::s;

const SAMPLE: &str = r#"
Texture2D<float4> image : register(t0);
RWByteAddressBuffer output : register(u0);
cbuffer Address : register(b0) { uint index; uint mip; }
[RootSignature("DescriptorTable(SRV(t0)), UAV(u0), RootConstants(num32BitConstants=2,b0)")]
[numthreads(1,1,1)] void main() {
    uint width, height, levels;
    image.GetDimensions(mip, width, height, levels);
    output.Store4(32 * index, asuint(image.Load(int3(0,0,mip))));
    output.Store4(32 * index + 16, asuint(image.Load(int3(width-1,height-1,mip))));
}
"#;

fn shape(format: DXGI_FORMAT, width: u32, height: u32, mips: u16) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(width), Height: height, DepthOrArraySize: 1, MipLevels: mips,
        Format: format, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        ..Default::default()
    }
}

fn texture_location(texture: &ID3D12Resource, mip: u32) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: the location is used only while this resource is held.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: mip },
    }
}

fn buffer_location(buffer: &ID3D12Resource, footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: the location is used only while this resource is held.
        pResource: unsafe { std::mem::transmute_copy(buffer) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
    }
}

fn pattern(format: DXGI_FORMAT, variant: usize, mip: usize) -> [u8; 16] {
    let color = 24u16 - mip as u16;
    let c = [color << 11, color << 5, color][variant].to_le_bytes();
    let value = (8 + 37 * variant + 4 * mip) as u8;
    if matches!(format, DXGI_FORMAT_BC1_UNORM | DXGI_FORMAT_BC1_UNORM_SRGB) {
        return [c[0], c[1], 0, 0, 0, 0, 0, 0, c[0], c[1], 0, 0, 0, 0, 0, 0];
    }
    if matches!(format, DXGI_FORMAT_BC3_UNORM | DXGI_FORMAT_BC3_UNORM_SRGB) {
        return [value, 0, 0, 0, 0, 0, 0, 0, c[0], c[1], 0, 0, 0, 0, 0, 0];
    }
    if matches!(format, DXGI_FORMAT_BC4_UNORM | DXGI_FORMAT_BC5_UNORM | DXGI_FORMAT_BC5_SNORM) {
        return [value, 0, 0, 0, 0, 0, 0, 0, value, 0, 0, 0, 0, 0, 0, 0];
    }
    if matches!(format, DXGI_FORMAT_BC7_UNORM | DXGI_FORMAT_BC7_UNORM_SRGB) {
        let mut bytes = [value; 16];
        bytes[0] = 0x40; // BC7 mode 6
        return bytes;
    }
    if format == DXGI_FORMAT_R16G16B16A16_FLOAT {
        let c = ([0x3c00u16, 0x3800, 0x3400][variant] + mip as u16).to_le_bytes();
        return [c[0], c[1], 0, 0, 0, 0, 0, 0x3c, c[0], c[1], 0, 0, 0, 0, 0, 0x3c];
    }
    if format == DXGI_FORMAT_R32_FLOAT {
        let c = (f32::from(value) / 128.0).to_le_bytes();
        return std::array::from_fn(|i| c[i % 4]);
    }
    assert!(matches!(format, DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB | DXGI_FORMAT_B8G8R8A8_UNORM));
    [value; 16]
}

fn rx9060() -> &'static crate::host::Host {
    let host = crate::host::host().expect("real D3D12 adapter");
    // SAFETY: plain adapter queries.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let adapter: IDXGIAdapter1 = factory.EnumAdapterByLuid(host.device.GetAdapterLuid()).unwrap();
        let adapter = adapter.GetDesc1().unwrap();
        let name = String::from_utf16_lossy(&adapter.Description);
        println!("TB64 adapter {:?} {:x}:{:x}", name.trim_end_matches('\0'), adapter.VendorId, adapter.DeviceId);
        assert_eq!((adapter.VendorId, adapter.DeviceId), (0x1002, 0x7590));
    }
    host
}

#[test]
#[ignore = "hardware test, run explicitly on the RX 9060 outside the game"]
fn tb64_small_textures_rx9060() {
    let host = rx9060();
    let device = &host.device;
    let mut cases = Vec::new();
    // SAFETY: plain layout queries.
    unsafe {
        for format in [
            DXGI_FORMAT_BC1_UNORM, DXGI_FORMAT_BC1_UNORM_SRGB, DXGI_FORMAT_BC7_UNORM,
            DXGI_FORMAT_BC7_UNORM_SRGB, DXGI_FORMAT_R16G16B16A16_FLOAT,
        ] {
            let d = shape(format, 256, 256, 7);
            let normal = device.GetResourceAllocationInfo(0, &[d]);
            let small = small_allocation(device, d).map(|info| info.SizeInBytes);
            println!("TB64 query-only f={} 256x256 levels=7 default={} small={small:?}", format.0, normal.SizeInBytes);
        }

        for format in [
            DXGI_FORMAT_BC1_UNORM, DXGI_FORMAT_BC1_UNORM_SRGB, DXGI_FORMAT_BC7_UNORM,
            DXGI_FORMAT_BC7_UNORM_SRGB, DXGI_FORMAT_R16G16B16A16_FLOAT,
        ] {
            for width in [16, 32, 64, 128, 256] {
                let d = shape(format, width, width, 1);
                let normal = device.GetResourceAllocationInfo(0, &[d]);
                let small = small_allocation(device, d).map(|info| info.SizeInBytes);
                assert_eq!(tested_small_size(&d), small.filter(|&b| b < DEFAULT_ALIGNMENT && normal.SizeInBytes == DEFAULT_ALIGNMENT));
                println!("TB64 query f={} {width}x{width} levels=1 default={} small={small:?}", format.0, normal.SizeInBytes);
                if let Some(bytes) = small.filter(|&b| b <= DEFAULT_ALIGNMENT && normal.SizeInBytes == DEFAULT_ALIGNMENT) {
                    for shift in 1..16 {
                        cases.push((d, bytes, shift * SMALL_ALIGNMENT));
                    }
                }
            }
        }
    }
    assert!(!cases.is_empty());
    for batch in cases.chunks(32) {
        check_placements(host, batch);
    }
    println!("TB64 passed {} placement/SRV cases", cases.len());
}

#[test]
#[ignore = "hardware test, run explicitly on the RX 9060 outside the game"]
fn tb66_small_mips_rx9060() {
    let host = rx9060();
    let mut cases = Vec::new();
    assert!(TB66_TEXTURES.windows(2).all(|pair| pair[0] < pair[1]));
    for &(format, width, height, levels, kib) in TB66_TEXTURES {
        let desc = shape(DXGI_FORMAT(format), width, height, levels);
        let expected = kib << 10;
        // SAFETY: plain layout query.
        let normal = unsafe { host.device.GetResourceAllocationInfo(0, &[desc]) };
        assert_eq!(normal.SizeInBytes, DEFAULT_ALIGNMENT, "{desc:?}");
        assert_eq!(tested_small_size(&desc), Some(expected), "{desc:?}");
        assert_eq!(small_allocation(&host.device, desc).map(|info| info.SizeInBytes), Some(expected), "{desc:?}");
        println!("TB66 format={format} {width}x{height} mips={levels} bytes={expected}");
        for shift in 1..16 {
            cases.push((desc, expected, shift * SMALL_ALIGNMENT));
        }
    }
    for format in [DXGI_FORMAT_BC1_UNORM, DXGI_FORMAT_BC1_UNORM_SRGB, DXGI_FORMAT_BC7_UNORM, DXGI_FORMAT_BC7_UNORM_SRGB] {
        assert_eq!(tested_small_size(&shape(format, 256, 256, 7)), None);
    }
    let mip_cases: usize = cases.iter().map(|(d, _, _)| usize::from(d.MipLevels)).sum();
    for batch in cases.chunks(32) {
        check_placements(host, batch);
    }
    println!("TB66 passed {} layouts x 15 offsets = {} placements, {mip_cases} mip levels with neighbors and aligned controls", TB66_TEXTURES.len(), cases.len());
}

struct MipCopy {
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    rows: u32,
    row_bytes: u64,
    pattern: [u8; 16],
}

struct Job {
    texture: ID3D12Resource,
    _upload: ID3D12Resource,
    back: ID3D12Resource,
    total: u64,
    mips: Vec<MipCopy>,
    shader_samples: Vec<u32>,
}

fn check_placements(host: &crate::host::Host, cases: &[(D3D12_RESOURCE_DESC, u64, u64)]) {
    let device = &host.device;
    const SRVS_PER_MIP: usize = 2;
    const BYTES_PER_SAMPLE: usize = 32;
    let samples: usize = cases.iter().map(|(d, _, _)| 3 * usize::from(d.MipLevels) * SRVS_PER_MIP).sum();
    // SAFETY: each transfer and descriptor names a live resource, kept until the fence.
    unsafe {
        let mut heap = None;
        device.CreateHeap(&D3D12_HEAP_DESC {
            SizeInBytes: 4 * DEFAULT_ALIGNMENT * cases.len() as u64,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES,
            ..Default::default()
        }, &mut heap).unwrap();
        let heap: ID3D12Heap = heap.unwrap();
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
        let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).unwrap();
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();

        let mut code: Option<ID3DBlob> = None;
        D3DCompile(SAMPLE.as_ptr().cast(), SAMPLE.len(), s!("tb64"), None, None, s!("main"), s!("cs_5_1"), 0, 0, &mut code, None).unwrap();
        let code = code.unwrap();
        let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
        let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes).unwrap();
        let pso: ID3D12PipelineState = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
            ..Default::default()
        }).unwrap();
        let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: samples as u32, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            ..Default::default()
        }).unwrap();
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
        let cpu = views.GetCPUDescriptorHandleForHeapStart().ptr;
        let gpu = views.GetGPUDescriptorHandleForHeapStart().ptr;
        let output_size = (samples * BYTES_PER_SAMPLE) as u64;
        let mut output = None;
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            D3D12_HEAP_FLAG_NONE,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: output_size, Height: 1, DepthOrArraySize: 1,
                MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            }, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, None, &mut output
        ).unwrap();
        let output: ID3D12Resource = output.unwrap();
        let sampled = host.read_back_buffer(output_size).unwrap();
        let mut jobs = Vec::new();
        let mut sample_index = 0;
        for (i, &(d, size, offset)) in cases.iter().enumerate() {
            // Adjacently placed resources get different data. The aligned
            // control is separate and gets the same data as the first.
            for (j, at) in [offset, offset + size, 3 * DEFAULT_ALIGNMENT].into_iter().enumerate() {
                let mut desc = d;
                let variant = if j == 1 { 1 + i % 2 } else { i % 2 };
                desc.Alignment = if j < 2 { SMALL_ALIGNMENT } else { 0 };
                let mut placed = None;
                device.CreatePlacedResource(&heap, i as u64 * 4 * DEFAULT_ALIGNMENT + at, &desc,
                    D3D12_RESOURCE_STATE_COPY_DEST, None, &mut placed).unwrap();
                let placed: ID3D12Resource = placed.unwrap();
                assert_eq!(
                    device.GetResourceAllocationInfo(0, &[placed.GetDesc()]).SizeInBytes,
                    if j < 2 { size } else { DEFAULT_ALIGNMENT },
                    "the resource size used by the engine must equal the size reserved in the pool"
                );
                let mip_count = usize::from(d.MipLevels);
                let mut footprints = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); mip_count];
                let mut rows = vec![0; mip_count];
                let mut row_bytes = vec![0; mip_count];
                let mut total = 0;
                device.GetCopyableFootprints(&desc, 0, u32::from(d.MipLevels), 0,
                    Some(footprints.as_mut_ptr()), Some(rows.as_mut_ptr()),
                    Some(row_bytes.as_mut_ptr()), Some(&mut total));
                let (upload, data) = host.upload_buffer(total).unwrap();
                let back = host.read_back_buffer(total).unwrap();
                list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
                    Anonymous: D3D12_RESOURCE_BARRIER_0 {
                        Aliasing: ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                            pResourceBefore: ManuallyDrop::new(None),
                            pResourceAfter: std::mem::transmute_copy(&placed),
                        }),
                    },
                    ..Default::default()
                }]);
                let mut mips = Vec::with_capacity(mip_count);
                let mut shader_samples = Vec::with_capacity(mip_count * SRVS_PER_MIP);
                for (mip, footprint) in footprints.into_iter().enumerate() {
                    let rows = rows[mip];
                    let row_bytes = row_bytes[mip];
                    let pattern = pattern(desc.Format, variant, mip);
                    let pitch = footprint.Footprint.RowPitch as usize;
                    for row in 0..rows as usize {
                        for k in 0..row_bytes as usize {
                            data.add(footprint.Offset as usize + row * pitch + k).write(pattern[k % pattern.len()]);
                        }
                    }
                    list.CopyTextureRegion(&texture_location(&placed, mip as u32), 0, 0, 0, &buffer_location(&upload, footprint), None);
                    mips.push(MipCopy { footprint, rows, row_bytes, pattern });
                    // Same level through a single-mip view and the full chain.
                    for (first, count, relative) in [(mip as u32, 1, 0), (0, u32::from(d.MipLevels), mip as u32)] {
                        let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                            Format: desc.Format,
                            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                Texture2D: D3D12_TEX2D_SRV {
                                    MostDetailedMip: first, MipLevels: count, ..Default::default()
                                },
                            },
                        };
                        device.CreateShaderResourceView(&placed, Some(&srv), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu + sample_index * step as usize });
                        sample_index += 1;
                        shader_samples.push(relative);
                    }
                }
                jobs.push(Job { texture: placed, _upload: upload, back, total, mips, shader_samples });
            }
        }
        assert_eq!(sample_index, samples);
        list.SetDescriptorHeaps(&[Some(views.clone())]);
        list.SetPipelineState(&pso);
        list.SetComputeRootSignature(&root);
        list.SetComputeRootUnorderedAccessView(1, output.GetGPUVirtualAddress());
        let mut sample_index = 0;
        for job in &jobs {
            let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_COPY_SOURCE;
            list.ResourceBarrier(&[crate::host::transition(&job.texture, D3D12_RESOURCE_STATE_COPY_DEST, read)]);
            for (mip, record) in job.mips.iter().enumerate() {
                list.CopyTextureRegion(&buffer_location(&job.back, record.footprint), 0, 0, 0, &texture_location(&job.texture, mip as u32), None);
            }
            for &mip in &job.shader_samples {
                list.SetComputeRootDescriptorTable(0, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu + sample_index as u64 * u64::from(step) });
                list.SetComputeRoot32BitConstant(2, sample_index as u32, 0);
                list.SetComputeRoot32BitConstant(2, mip, 1);
                list.Dispatch(1, 1, 1);
                sample_index += 1;
            }
        }
        list.ResourceBarrier(&[crate::host::transition(&output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        list.CopyBufferRegion(&sampled, 0, &output, 0, output_size);
        list.Close().unwrap();
        queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
        queue.Signal(&fence, 1).unwrap();
        let event = CreateEventW(None, false, false, None).unwrap();
        let registered = fence.SetEventOnCompletion(1, event);
        let waited = registered.map(|()| WaitForSingleObject(event, 10_000));
        CloseHandle(event).unwrap();
        assert!(device.GetDeviceRemovedReason().is_ok(), "device lost during placement test");
        assert_eq!(waited.unwrap(), WAIT_OBJECT_0, "GPU test fence did not finish");
        assert_eq!(fence.GetCompletedValue(), 1);
        for (i, job) in jobs.iter().enumerate() {
            let mut mapped = std::ptr::null_mut();
            job.back.Map(0, None, Some(&mut mapped)).unwrap();
            let data = std::slice::from_raw_parts(mapped.cast::<u8>(), job.total as usize);
            for (level, mip) in job.mips.iter().enumerate() {
                for row in 0..mip.rows as usize {
                    let start = mip.footprint.Offset as usize + row * mip.footprint.Footprint.RowPitch as usize;
                    for (column, &byte) in data[start..start + mip.row_bytes as usize].iter().enumerate() {
                        assert_eq!(byte, mip.pattern[column % mip.pattern.len()], "GPU copy mismatch: case {:?}, job {i}, mip {level}, row {row}, byte {column}", cases[i / 3]);
                    }
                }
            }
            job.back.Unmap(0, None);
        }
        let mut mapped = std::ptr::null_mut();
        sampled.Map(0, None, Some(&mut mapped)).unwrap();
        let data = std::slice::from_raw_parts(mapped.cast::<u8>(), output_size as usize);
        let mut chunks = data.chunks_exact(BYTES_PER_SAMPLE);
        for case in cases {
            let count = usize::from(case.0.MipLevels) * SRVS_PER_MIP;
            let parts = std::array::from_fn::<_, 3, _>(|_| chunks.by_ref().take(count).collect::<Vec<_>>());
            for (i, ((a, neighbor), control)) in parts[0].iter().zip(&parts[1]).zip(&parts[2]).enumerate() {
                assert_eq!(a, control, "SRV at 4 KiB differs from its control: case {case:?}, mip {}, view {}", i / 2, i % 2);
                assert_ne!(a, neighbor, "adjacent SRV must show its own data: case {case:?}, mip {}, view {}", i / 2, i % 2);
            }
            for views in parts[0].chunks_exact(SRVS_PER_MIP) {
                assert_eq!(views[0], views[1], "the two views must sample the same mip: case {case:?}");
            }
        }
        assert!(chunks.next().is_none());
        sampled.Unmap(0, None);
    }
}
