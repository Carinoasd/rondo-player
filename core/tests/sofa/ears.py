# 做出 ears.sofa（要 netCDF4）；用 h5py 直接寫的，讀 SOFA 檔的程式庫不收。
# 自製的假耳朵：一圈 24 個方向，兩耳只有時間差與大小差，再加一點尾巴
import netCDF4, numpy as np, sys
R,N=44100,128
az=np.arange(0,360,15.); M=len(az)
ir=np.zeros((M,2,N))
t=np.arange(N)
for m,a in enumerate(az):
    s=np.sin(np.radians(a))           # 正的在左邊
    for e,k in ((0,1),(1,-1)):
        late=30-k*s*11.0; g=0.5*10**(k*s*6/20)
        x=np.sinc(t-late)*np.where(abs(t-late)<16,.5+.5*np.cos(np.pi*(t-late)/16),0)
        ir[m,e]=g*x
f=netCDF4.Dataset(sys.argv[1],'w',format='NETCDF4')
for k,v in dict(Conventions='SOFA',Version='1.0',SOFAConventions='SimpleFreeFieldHRIR',SOFAConventionsVersion='1.0',DataType='FIR',RoomType='free field',Title='Rondo test ears',APIName='test',APIVersion='1',AuthorContact='-',Organization='-',License='-',DatabaseName='test',ListenerShortName='test',DateCreated='2026-12-24 00:00:00',DateModified='2026-12-24 00:00:00').items(): f.setncattr(k,v)
for k,n in dict(M=M,R=2,E=1,N=N,C=3,I=1).items(): f.createDimension(k,n)
def put(n,data,names,**a):
    d=f.createVariable(n,'f8',tuple(names),zlib=True,shuffle=True); d[...]=np.asarray(data,'f8')
    for k,v in a.items(): d.setncattr(k,v)
pos=dict(Type='cartesian',Units='metre')
put('ListenerPosition',[[0,0,0]],'IC',**pos)
put('ListenerView',[[1,0,0]],'IC',**pos)
put('ListenerUp',[[0,0,1]],'IC')
put('ReceiverPosition',[[[0],[.09],[0]],[[0],[-.09],[0]]],'RCI',**pos)
put('EmitterPosition',[[[0],[0],[0]]],'ECI',**pos)
put('SourcePosition',np.c_[az,0*az,0*az+1],'MC',Type='spherical',Units='degree, degree, metre')
put('Data.IR',np.round(ir*32768)/32768,'MRN')
put('Data.SamplingRate',[R],'I',Units='hertz')
put('Data.Delay',[[0,0]],'IR')

f.close()
